import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { after, test } from "node:test";
import { execFileSync, spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { createRequire } from "node:module";
import { ESLint } from "eslint";
import { ESLint as ESLint9 } from "eslint9";
import parser from "@typescript-eslint/parser";
import plugin from "../npm/eslint-plugin-flatcap/src/index.js";

const root = fs.mkdtempSync(path.join(os.tmpdir(), "flatcap-tests-"));
after(() => fs.rmSync(root, { recursive: true, force: true }));
const write = (file, text) => {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, text);
  return file;
};
const json = (file, value) => write(file, JSON.stringify(value));
json(path.join(root, "package.json"), {
  private: true,
  type: "module",
  workspaces: ["packages/**", "apps/*"],
});
write(path.join(root, "eslint.config.js"), "export default [];\n");

function pkg(location, patch = {}) {
  const dir = path.join(root, "packages", location);
  const name = `@-/${location
    .split("/")
    .map((s) => s.replace(/^[+@]/, ""))
    .join(".")}`;
  const manifest = {
    name,
    type: "module",
    imports: { "#impl": "./impl.ts" },
    exports: { ".": "./+.ts" },
    ...patch,
  };
  json(path.join(dir, "package.json"), manifest);
  write(path.join(dir, "README.md"), `# ${name}\n`);
  write(path.join(dir, "+.ts"), 'export { value } from "#impl";');
  write(path.join(dir, "impl.ts"), "export const value = 1;");
  return { dir, name, manifest, file: (name = "impl.ts") => path.join(dir, name) };
}
const app = pkg("org/example/app");
const other = pkg("org/example/other");
const protectedPackage = pkg("org/example/app/_context");
const privatePackage = pkg("org/example/app/__parts/key");
const nestedRestricted = pkg("org/example/app/__parts/key/_helpers");
const detached = pkg("org/example/app/+entry");
const detachedChild = pkg("org/example/app/+entry/child");
const child = pkg("org/example/app/child");
const wrapper = pkg("com/npmjs/example", { imports: {}, dependencies: { example: "catalog:" } });

function engine(rule, Engine = ESLint, settings = {}) {
  return new Engine({
    cwd: root,
    overrideConfigFile: true,
    overrideConfig: [
      {
        files: ["**/*.{js,jsx,ts,tsx,mjs,cjs,mts,cts}"],
        languageOptions: { parser },
        plugins: { flatcap: plugin },
        settings: { flatcap: settings },
        rules: typeof rule === "string" ? { [`flatcap/${rule}`]: "error" } : rule,
      },
    ],
  });
}
/**
 * Differential mode: with FLATCAP_CHECK_BINARY set, every lint() also runs the Rust checker over the
 * same code at the same path with the same settings and requires identical findings for the rules
 * under test (npm run test:differential).
 */
const checkBinary = process.env.FLATCAP_CHECK_BINARY;
function rustMessages(rules, code, file, settings) {
  const existed = fs.existsSync(file);
  const previous = existed ? fs.readFileSync(file) : null;
  write(file, code);
  try {
    const run = spawnSync(
      checkBinary,
      ["--cwd", root, "--settings", JSON.stringify(settings), "--format", "json", file],
      { encoding: "utf8", maxBuffer: 1 << 26 },
    );
    assert.ok(run.status === 0 || run.status === 1, run.stderr);
    return JSON.parse(run.stdout).filter((m) => rules.includes(m.ruleId));
  } finally {
    if (existed) fs.writeFileSync(file, previous);
    else fs.rmSync(file);
  }
}
const shape = (m) => JSON.stringify([m.line, m.column, m.endLine, m.endColumn, m.ruleId, m.messageId, m.message]);
const sorted = (messages) => messages.map(shape).sort();
async function lint(rule, code, file = app.file(), Engine = ESLint, settings = {}) {
  const results = await engine(rule, Engine, settings).lintText(code, { filePath: file });
  assert.equal(results[0].fatalErrorCount, 0, JSON.stringify(results[0].messages));
  if (checkBinary) {
    const rules = typeof rule === "string" ? [`flatcap/${rule}`] : Object.keys(rule);
    const rust = rustMessages(rules, code, file, settings);
    assert.deepEqual(
      sorted(rust),
      sorted(results[0].messages),
      `Rust checker differs from the plugin for ${rules} in ${file}`,
    );
  }
  return results[0].messages;
}
async function expect(rule, code, ids, file, Engine, settings) {
  const messages = await lint(rule, code, file, Engine, settings);
  assert.deepEqual(
    messages.map((m) => m.messageId),
    ids,
    JSON.stringify(messages),
  );
}

for (const [version, Engine] of [
  ["ESLint 9", ESLint9],
  ["ESLint 10", ESLint],
]) {
  test(`${version}: flat recommended config is directly usable`, async () => {
    const instance = new Engine({
      cwd: root,
      overrideConfigFile: true,
      overrideConfig: [
        { files: ["**/*.ts"], languageOptions: { parser } },
        plugin.configs.recommended,
      ],
    });
    const result = await instance.lintText('export { value } from "#impl";', {
      filePath: app.file("+.ts"),
    });
    assert.deepEqual(result[0].messages, []);
  });
  for (const code of [
    'import "./local";',
    'export { value } from "../local";',
    'export * from "./local";',
    'import("./local");',
    "import(`./local`);",
    'require("./local");',
    'require.resolve("./local");',
    'type T = import("./local").T;',
    'import value = require("./local");',
  ])
    test(`${version}: relative syntax ${code}`, () =>
      expect("no-relative-imports", code, ["relativeImport"], app.file(), Engine));
  test(`${version}: dynamic unknown imports do not crash`, () =>
    expect(
      "no-relative-imports",
      "import(variable); require(variable); import(`./${variable}`);",
      [],
      app.file(),
      Engine,
    ));
  test(`${version}: comments and strings are not imports`, () =>
    expect(
      "no-relative-imports",
      'const text = \'import "./x"\'; // import "./x"',
      [],
      app.file(),
      Engine,
    ));
}

test("relative test imports stay inside their package", async () => {
  await expect(
    "no-relative-imports",
    'import "../impl.ts";',
    [],
    app.file("__tests__/app.test.ts"),
  );
  await expect(
    "no-workspace-import-bypass",
    'import "../impl.ts";',
    [],
    app.file("__tests__/app.test.ts"),
  );
  await expect(
    "no-workspace-import-bypass",
    'import "../../other/impl.ts";',
    ["bypass"],
    app.file("__tests__/app.test.ts"),
  );
});
test("framework src exception is opt-in", async () => {
  await expect(
    "no-relative-imports",
    'import "./x";',
    ["relativeImport"],
    app.file("src/screen.tsx"),
  );
  await expect("no-relative-imports", 'import "./x";', [], app.file("src/screen.tsx"), ESLint, {
    allowSourceDirectory: true,
  });
});
test("crates/ is not an exempt Rust layout", async () => {
  await expect(
    "no-relative-imports",
    'import "./x";',
    ["relativeImport"],
    app.file("crates/my-crate/lib.ts"),
  );
  await expect(
    "flat-package-files",
    "",
    ["nestedPackageFile"],
    app.file("crates/my-crate/lib.ts"),
  );
});
test("TypeScript in rust src/ is not a framework src/ exception", async () => {
  const mixed = pkg("org/example/rust-mixed");
  write(
    mixed.file("Cargo.toml"),
    '[package]\nname = "org-example-rust-mixed"\nversion = "0.1.0"\n',
  );
  write(mixed.file("src/lib.rs"), "pub fn hi() {}\n");
  await expect("no-relative-imports", 'import "./x";', ["relativeImport"], mixed.file("src/lib.ts"));
  await expect("flat-package-files", "", ["nestedPackageFile"], mixed.file("src/lib.ts"));
});
test("asset and dot folders skip source conventions", async () => {
  for (const folder of ["@assets/nested", ".storybook", "generated/output"])
    await expect("no-relative-imports", 'import "./x";', [], app.file(`${folder}/data.ts`));
});
function rustPkg(location, cargoBody = "", npmPatch = {}) {
  const dir = path.join(root, "packages", location);
  const name = `@-/${location
    .split("/")
    .map((s) => s.replace(/^[+@]/, ""))
    .join(".")}`;
  const crate =
    cargoBody.match(/name\s*=\s*"([^"]+)"/)?.[1] ??
    location
      .split("/")
      .map((s) => s.replace(/^[+@]/, ""))
      .join("-");
  json(path.join(dir, "package.json"), { name, type: "module", ...npmPatch });
  write(path.join(dir, "README.md"), `# ${name}\n`);
  write(
    path.join(dir, "Cargo.toml"),
  cargoBody || `[package]\nname = "${crate}"\nversion = "0.1.0"\n`,
  );
  write(path.join(dir, "src/lib.rs"), "pub fn ok() {}\n");
  const probe = write(path.join(dir, "probe.ts"), "export {};\n");
  return {
    dir,
    name,
    probe,
    file: (rel = "probe.ts") => path.join(dir, rel),
    crate,
  };
}
function workspaceCargo(locations, extra = "") {
  const members = locations.map((loc) => `  "packages/${loc}"`).join(",\n");
  const deps = locations
    .map((loc) => {
      const crate = loc
        .split("/")
        .map((s) => s.replace(/^[+@]/, ""))
        .join("-");
      return `[workspace.dependencies.${crate}]\npath = "packages/${loc}"`;
    })
    .join("\n\n");
  write(
    path.join(root, "Cargo.toml"),
    `[workspace]\nmembers = [\n${members}\n]\n\n${deps}${extra ? `\n\n${extra}` : ""}\n`,
  );
}
test("flat files, nested packages, tests, and + export trees", async () => {
  await expect("flat-package-files", "", [], app.file());
  await expect("flat-package-files", "", ["nestedPackageFile"], app.file("nested/orphan.ts"));
  await expect("flat-package-files", "", [], protectedPackage.file());
  await expect("flat-package-files", "", [], app.file("__tests__/fixtures/deep.test.ts"));
  await expect("flat-package-files", "", [], app.file("+/nested/api.ts"));
  await expect(
    "flat-package-files",
    "",
    ["missingPackage"],
    path.join(root, "packages/org/orphan.ts"),
  );
});
test("protected package boundaries include separator and scope", async () => {
  await expect(
    "no-encapsulation-violating-imports",
    `import "${protectedPackage.name}";`,
    [],
    app.file(),
  );
  await expect(
    "no-encapsulation-violating-imports",
    `export * from "${protectedPackage.name}/subpath";`,
    [],
    child.file(),
  );
  await expect(
    "no-encapsulation-violating-imports",
    `require("${protectedPackage.name}");`,
    ["internalImport"],
    other.file(),
  );
  const similarlyNamed = pkg("org/example/application");
  await expect(
    "no-encapsulation-violating-imports",
    `import "${protectedPackage.name}";`,
    ["internalImport"],
    similarlyNamed.file(),
  );
});
test("private packages only admit their owner and themselves", async () => {
  await expect(
    "no-encapsulation-violating-imports",
    `import "${privatePackage.name}";`,
    [],
    app.file(),
  );
  await expect(
    "no-encapsulation-violating-imports",
    `import "${privatePackage.name}";`,
    [],
    privatePackage.file(),
  );
  await expect(
    "no-encapsulation-violating-imports",
    `import "${privatePackage.name}";`,
    ["privateImport"],
    child.file(),
  );
});
test("nested protected segments cannot conceal outer private boundaries", async () => {
  await expect(
    "no-encapsulation-violating-imports",
    `import "${nestedRestricted.name}";`,
    ["privateImport"],
    other.file(),
  );
  await expect(
    "no-encapsulation-violating-imports",
    `import "${nestedRestricted.name}";`,
    [],
    privatePackage.file(),
  );
});
test("detached restriction is inherited by descendants", async () => {
  for (const owner of [detached, detachedChild])
    await expect(
      "no-encapsulation-violating-imports",
      `import "${protectedPackage.name}";`,
      ["internalImport"],
      owner.file(),
    );
  await expect("package-name-matches-path", "", [], detached.file());
});
test("#alias cannot conceal protected dependency", async () => {
  const alias = pkg("org/example/aliased", { imports: { "#secret": protectedPackage.name } });
  await expect(
    "no-encapsulation-violating-imports",
    'import "#secret";',
    ["internalImport"],
    alias.file(),
  );
  await expect(
    "no-undeclared-dependencies",
    'import "#secret";',
    ["undeclaredDependency"],
    alias.file(),
  );
});
test("apps cannot import private packages", async () => {
  const file = write(path.join(root, "apps/web/index.ts"), "");
  json(path.join(path.dirname(file), "package.json"), { name: "web" });
  await expect(
    "no-encapsulation-violating-imports",
    `import "${protectedPackage.name}";`,
    ["internalImport"],
    file,
  );
});
test("relative, absolute, and file URL imports cannot cross boundaries", async () => {
  for (const specifier of ["../other/impl.ts", other.file(), `file://${other.file()}`])
    await expect("no-workspace-import-bypass", `import ${JSON.stringify(specifier)};`, ["bypass"]);
});
test("imports map cannot reach into a nested package", async () => {
  const parent = pkg("org/nested", { imports: { "#secret": "./child/impl.ts" } });
  pkg("org/nested/child");
  await expect("no-workspace-import-bypass", 'import "#secret";', ["bypass"], parent.file());
});
test("symlink imports cannot leave their package", async () => {
  const alias = pkg("org/symlink", { imports: { "#secret": "./linked.ts" } });
  fs.symlinkSync(other.file(), alias.file("linked.ts"));
  await expect("no-workspace-import-bypass", 'import "#secret";', ["bypass"], alias.file());
  await expect("no-workspace-import-bypass", 'import "./linked.ts";', ["bypass"], alias.file());
  await expect("no-workspace-import-bypass", 'import "./linked";', ["bypass"], alias.file());
});
test("dependency declarations include peers, optional, dev and self; builtins need none", async () => {
  const deps = pkg("org/deps", {
    dependencies: { one: "catalog:" },
    peerDependencies: { two: "*" },
    optionalDependencies: { three: "*" },
    devDependencies: { four: "*" },
  });
  await expect(
    "no-undeclared-dependencies",
    `import "one"; import "two/subpath"; import "three"; import "four"; import "node:fs"; import "fs"; import "bun:test"; import "${deps.name}";`,
    [],
    deps.file(),
  );
  await expect(
    "no-undeclared-dependencies",
    'import "missing/subpath";',
    ["undeclaredDependency"],
    deps.file(),
  );
});
test("#imports resolve exact, conditional, pattern, and blocked targets", async () => {
  const mapped = pkg("org/mapped", {
    imports: {
      "#exact": "./impl.ts",
      "#conditional": { types: "./impl.ts", default: "./impl.ts" },
      "#parts/*": "./*.ts",
      "#parts/blocked": null,
    },
  });
  await expect(
    "no-unresolved-imports",
    'import "#exact"; import "#conditional"; import "#parts/impl";',
    [],
    mapped.file(),
  );
  for (const key of ["#missing", "#parts/missing", "#parts/blocked"])
    await expect("no-unresolved-imports", `import "${key}";`, ["unresolvedImport"], mapped.file());
});
test("circular #aliases are reported instead of recursing forever", async () => {
  const cyclic = pkg("org/cyclic", { imports: { "#a": "#b", "#b": "#a" } });
  await expect("no-unresolved-imports", 'import "#a";', ["unresolvedImport"], cyclic.file());
});
test("workspace exports resolve root, subpath, query, patterns, and conditional targets", async () => {
  const exported = pkg("org/exported", {
    exports: {
      ".": { types: "./+.ts", import: "./+.ts" },
      "./server": "./+server.ts",
      "./*": "./+*.ts",
      "./blocked": null,
    },
  });
  write(exported.file("+server.ts"), 'export { value } from "#impl";');
  await expect(
    "no-unresolved-imports",
    `import "${exported.name}"; import "${exported.name}/server?raw";`,
    [],
  );
  await expect("no-unresolved-imports", `import "${exported.name}/blocked";`, [
    "unexportedSubpath",
  ]);
  await expect("no-unresolved-imports", `import "${other.name}/impl.ts";`, ["unexportedSubpath"]);
  await expect("no-unresolved-imports", `import "${exported.name}/missing";`, [
    "missingExportTarget",
  ]);
  await expect("no-unresolved-imports", 'import "@-/org.not-found";', ["unknownPackage"]);
  await expect("no-unresolved-imports", `import "${detached.name}";`, []);
});
test("private scripts require shebangs and executable mode", async () => {
  const file = write(app.file("__build.ts"), "console.log(1);");
  fs.chmodSync(file, 0o644);
  await expect(
    "private-script-files",
    "console.log(1);",
    process.platform === "win32" ? ["missingShebang"] : ["missingShebang", "notExecutable"],
    file,
  );
  fs.chmodSync(file, 0o755);
  await expect("private-script-files", "#!/usr/bin/env node\nconsole.log(1);", [], file);
});
test("private scripts cannot export, but can declare a TypeScript module marker", async () => {
  await expect(
    "no-export-from-private-file",
    "export const value = 1;",
    ["exportFromPrivateFile"],
    app.file("__build.ts"),
  );
  await expect("no-export-from-private-file", "export {};", [], app.file("__build.ts"));
  await expect(
    "no-export-from-private-file",
    "export const helper = 1;",
    [],
    app.file("-helper.ts"),
  );
});
test("public APIs only re-export; wrappers may use export *", async () => {
  await expect("public-entrypoints", 'export { value } from "#impl";', [], app.file("+.ts"));
  await expect("public-entrypoints", "export {};", [], app.file("+.ts"));
  await expect(
    "public-entrypoints",
    "export {}; export const value = 1;",
    ["implementationInEntrypoint"],
    app.file("+.ts"),
  );
  await expect(
    "public-entrypoints",
    'export * from "#impl";',
    ["wildcardExport"],
    app.file("+.ts"),
  );
  await expect(
    "public-entrypoints",
    "export const value = 1;",
    ["implementationInEntrypoint"],
    app.file("+.ts"),
  );
  await expect(
    "public-entrypoints",
    'import "#impl"; export { value } from "#impl";',
    ["implementationInEntrypoint"],
    app.file("+.ts"),
  );
  await expect(
    "public-entrypoints",
    'export { value } from "upstream";',
    ["nonSubpathExport"],
    app.file("+.ts"),
  );
  await expect("public-entrypoints", 'export * from "example";', [], wrapper.file("+.ts"));
  await expect(
    "public-entrypoints",
    "export const value = 1;",
    ["implementationInEntrypoint"],
    wrapper.file("+.ts"),
  );
});
test("packages never re-export another package; npm wrappers do", async () => {
  const rule = "no-cross-package-reexports";
  const aliased = pkg("org/example/aliased", {
    imports: { "#impl": "./impl.ts", "#other": "@-/org.example.other", "#again": "#other" },
  });
  await expect(rule, 'export { value } from "#impl";', [], app.file("+.ts"));
  await expect(rule, 'import { value } from "#impl"; export { value };', [], app.file());
  await expect(rule, 'export { value } from "@-/org.example.app";', [], app.file());
  await expect(rule, 'import { value } from "@-/org.example.other"; const x = value; export { x };', [], app.file());
  await expect(rule, 'export { value } from "@-/org.example.other";', ["reexportFrom"], app.file());
  // Its own protected and private descendants are the package's implementation; other children are packages of their own.
  await expect(rule, 'export { value } from "@-/org.example.app._context";', [], app.file());
  await expect(rule, 'import { value } from "@-/org.example.app.__parts.key"; export { value };', [], app.file());
  await expect(rule, 'export { value } from "@-/org.example.app.child";', ["reexportFrom"], app.file());
  await expect(rule, 'export { value } from "@-/org.example.app.entry";', ["reexportFrom"], app.file());
  await expect(rule, 'export { value } from "@-/org.example.app._context";', ["reexportFrom"], other.file());
  await expect(rule, 'export * from "@-/org.example.other";', ["reexportFrom"], app.file());
  await expect(rule, 'export type {} from "upstream/types";', [], app.file());
  await expect(rule, 'export {} from "upstream";', [], app.file());
  await expect(rule, 'export * as other from "upstream";', ["reexportFrom"], app.file());
  await expect(rule, 'export type { Value } from "upstream";', ["reexportFrom"], app.file());
  await expect(rule, 'export { value } from "#other";', ["reexportFrom"], aliased.file());
  await expect(rule, 'export { value } from "#again";', ["reexportFrom"], aliased.file());
  await expect(
    rule,
    'import { value, other as renamed } from "@-/org.example.other"; export { value, renamed as other };',
    ["reexportBinding", "reexportBinding"],
    app.file(),
  );
  await expect(
    rule,
    'import type { Value } from "upstream"; export type { Value };',
    ["reexportBinding"],
    app.file(),
  );
  await expect(rule, 'import value from "upstream"; export default value;', ["reexportBinding"], app.file());
  await expect(
    rule,
    'import * as other from "upstream"; export const value = other.deep.value;',
    ["reexportBinding"],
    app.file(),
  );
  await expect(
    rule,
    'import * as other from "upstream"; export const value = other.make();',
    [],
    app.file(),
  );
  await expect(
    rule,
    'import type { Value } from "upstream"; export type Alias = Value;',
    ["reexportBinding"],
    app.file(),
  );
  await expect(
    rule,
    'import type * as other from "upstream"; export type Alias = other.Value;',
    ["reexportBinding"],
    app.file(),
  );
  await expect(
    rule,
    'import type { Value } from "upstream"; export type Alias = Value<string>; export type Union = Value | null;',
    [],
    app.file(),
  );
  await expect(rule, 'export * from "example";', [], wrapper.file("+.ts"));
  await expect(rule, 'import { value } from "example"; export { value };', [], wrapper.file());
});
test("public API may re-export generated dash-prefixed files", async () => {
  const generated = pkg("org/generated", { imports: { "#types": "./-types.ts" } });
  write(generated.file("-types.ts"), "// Generated by a tool. Do not edit.\nexport const value = 1;");
  await expect(
    "public-entrypoints",
    'export { value } from "#types";',
    [],
    generated.file("+.ts"),
  );
});
test("generated files are dash-prefixed and open with a generated notice", async () => {
  const generated = pkg("org/generated-files");
  const notices = [
    "// Generated by Rex from counter::Counter (src/lib.rs). Do not edit.\n",
    "// @generated by protoc-gen-es v2.10.0\n",
    "/* Bindings. */\n// This file has been generated by TauRPC. Do not edit this file manually.\n",
    "#!/usr/bin/env bun\n/**\n * Settings routes.\n *\n * Generated from the settings model by _settings-routes.\n */\n",
    "// Indexes the pages. Generated; do not edit.\n",
  ];
  for (const notice of notices) {
    await expect("generated-files", `${notice}export const value = 1;`, [], generated.file("-types.ts"));
    await expect(
      "generated-files",
      `${notice}export const value = 1;`,
      ["unprefixedGenerated"],
      generated.file("types.ts"),
    );
  }
  for (const code of [
    "export const value = 1;",
    "// Reads the generated manifest.\nexport const value = 1;",
    "// Kotlin writes it through the views\n// generated from this layout (Views.kt).\nexport const value = 1;",
    "export const value = 1;\n// Generated by a tool. Do not edit.",
  ]) {
    await expect("generated-files", code, ["missingNotice"], generated.file("-types.ts"));
    await expect("generated-files", code, [], generated.file("types.ts"));
  }
});
test("manifest covers +server, README CRLF, wildcard and nested exports", async () => {
  const valid = pkg("org/manifest", {
    exports: {
      ".": "./+server.ts",
      "./foo/bar": "./+foo__bar.ts",
      "./nested/x": "./+/nested/x.ts",
      "./items/*": "./+items__*.ts",
    },
  });
  for (const file of ["+server.ts", "+foo__bar.ts", "+/nested/x.ts"])
    write(valid.file(file), 'export { value } from "#impl";');
  write(valid.file("README.md"), `# ${valid.name}\r\n`);
  await expect("package-manifest", "", [], valid.file());
});
test("manifest reports malformed JSON, missing README, imports, exports, and dependency protocols", async () => {
  const invalid = pkg("org/invalid", {
    imports: {},
    exports: { ".": "./impl.ts" },
    dependencies: { [app.name]: "*" },
  });
  fs.unlinkSync(invalid.file("README.md"));
  const messages = await lint("package-manifest", "", invalid.file());
  assert.equal(messages.length, 1);
  for (const detail of ["missing README.md", "must use workspace:", "must use ./+"])
    assert.ok(messages[0].message.includes(detail), messages[0].message);
  write(invalid.file("package.json"), "{");
  await expect("package-manifest", "", ["invalidManifest"], invalid.file());
});
test("manifest rejects path traversal and missing targets", async () => {
  const bad = pkg("org/targets", {
    imports: { "#escape": "../impl.ts", "#missing": "./missing.ts" },
    exports: { ".": "./../+.ts" },
  });
  const messages = await lint("package-manifest", "", bad.file());
  for (const detail of ["invalid imports target", "does not exist", "invalid exports"])
    assert.ok(messages[0].message.includes(detail), messages[0].message);
});
test("manifest rejects invalid nested conditional targets", async () => {
  const invalid = pkg("org/invalid-condition", {
    imports: { "#impl": { types: 42, default: "./impl.ts" } },
    exports: { ".": { types: false, default: "./+.ts" } },
  });
  const messages = await lint("package-manifest", "", invalid.file());
  assert.match(messages[0].message, /imports\[#impl\] has an invalid target/);
  assert.match(messages[0].message, /exports\[\.\] has an invalid target/);
});
test("manifest requires single underscore bin entries", async () => {
  const script = pkg("org/script");
  write(script.file("_build.ts"), "#!/usr/bin/env node\n");
  assert.match((await lint("package-manifest", "", script.file()))[0].message, /bin\[_build\]/);
  json(script.file("package.json"), { ...script.manifest, bin: { _build: "./_build.ts" } });
  await expect("package-manifest", "", [], script.file());
});
test("root config finds invalid packages without source files", async () => {
  json(path.join(root, "packages/org/empty/package.json"), { name: "wrong" });
  const messages = await lint("package-manifest", "", path.join(root, "eslint.config.js"));
  assert.ok(messages.some((m) => m.message.includes("org/empty/package.json")));
});
test("root config reports duplicate detached and normal package names", async () => {
  pkg("org/duplicate");
  pkg("org/+duplicate");
  const messages = await lint("package-manifest", "", path.join(root, "eslint.config.js"));
  assert.ok(messages.some((m) => m.message.includes("duplicate workspace name @-/org.duplicate")));
});
test("repeat linting and manifest edits never suppress diagnostics", async () => {
  const target = pkg("org/repeated", { name: "wrong" });
  const instance = engine("package-name-matches-path");
  for (let i = 0; i < 2; i++)
    assert.equal((await instance.lintText("", { filePath: target.file() }))[0].messages.length, 1);
  json(target.file("package.json"), { ...target.manifest, name: "@-/org.repeated" });
  assert.equal((await instance.lintText("", { filePath: target.file() }))[0].messages.length, 0);
  json(target.file("package.json"), { ...target.manifest, name: "wrong-again" });
  assert.equal((await instance.lintText("", { filePath: target.file() }))[0].messages.length, 1);
});
test("root detection works when ESLint cwd is a nested package", async () => {
  const instance = new ESLint({
    cwd: app.dir,
    overrideConfigFile: true,
    overrideConfig: [
      {
        files: ["**/*.ts"],
        languageOptions: { parser },
        plugins: { flatcap: plugin },
        rules: { "flatcap/package-name-matches-path": "error" },
      },
    ],
  });
  assert.deepEqual((await instance.lintText("", { filePath: app.file() }))[0].messages, []);
});
test("non-Haniverse paths and custom roots/scopes are supported", async () => {
  const custom = path.join(root, "custom");
  const dir = path.join(custom, "modules/net/example/lib");
  json(path.join(dir, "package.json"), { name: "@example/net.example.lib" });
  await expect("package-name-matches-path", "", [], path.join(dir, "impl.ts"), ESLint, {
    rootDir: custom,
    packagesDir: "modules",
    scope: "@example",
  });
});

test("Oxlint loads the npm plugin and executes AST and manifest rules", () => {
  const require = createRequire(import.meta.url);
  const binary = path.join(path.dirname(require.resolve("oxlint/package.json")), "bin/oxlint");
  const pluginPath = fileURLToPath(
    new URL("../npm/eslint-plugin-flatcap/src/index.js", import.meta.url),
  );
  const config = json(path.join(root, ".oxlintrc.json"), {
    jsPlugins: [{ name: "flatcap", specifier: pluginPath }],
    rules: { "flatcap/no-relative-imports": "error", "flatcap/package-name-matches-path": "error" },
  });
  const file = write(
    app.file("oxlint-test.ts"),
    'import "./impl"; type T = import("./impl").Value; import value = require("./impl"); import(`./impl`);',
  );
  const result = spawnSync(binary, ["-c", config, file], { cwd: root, encoding: "utf8" });
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.match(result.stdout + result.stderr, /relativeImport|Use a package import/);
  assert.equal((result.stdout.match(/Use a package import/g) ?? []).length, 4, result.stdout);
  write(file, 'import "#impl";');
  const passing = spawnSync(binary, ["-c", config, file], { cwd: root, encoding: "utf8" });
  assert.equal(passing.status, 0, passing.stdout + passing.stderr);
});

test("Oxlint multi-file checks never reuse another file's package or entrypoint state", () => {
  const require = createRequire(import.meta.url);
  const binary = path.join(path.dirname(require.resolve("oxlint/package.json")), "bin/oxlint");
  const pluginPath = fileURLToPath(
    new URL("../npm/eslint-plugin-flatcap/src/index.js", import.meta.url),
  );
  const first = pkg("net/multifile/first", { dependencies: { first: "*" } });
  const second = pkg("net/multifile/second", { dependencies: { second: "*" } });
  write(first.file(), 'import "first"; export const value = 1;');
  write(second.file(), 'import "second"; export const value = 1;');
  const config = json(path.join(root, "multi.oxlintrc.json"), {
    jsPlugins: [{ name: "flatcap", specifier: pluginPath }],
    rules: plugin.configs.oxlint.rules,
  });
  const result = spawnSync(binary, ["-c", config, first.dir, second.dir], {
    cwd: root,
    encoding: "utf8",
  });
  assert.equal(result.status, 0, result.stdout + result.stderr);
});

test("rust-only package omits TypeScript exports and imports", async () => {
  const only = rustPkg("org/example/rust-only");
  workspaceCargo(["org/example/rust-only"]);
  const messages = await lint("package-manifest", "", only.probe);
  assert.equal(messages.length, 0, JSON.stringify(messages));
  assert.ok(
    !messages.some((m) => m.message.includes("exports must expose")),
  );
});
test("rust manifest enforces crate name, layout, workspace deps, and tests", async () => {
  const bad = rustPkg(
    "org/example/rust-bad",
    '[package]\nname = "wrong"\nversion = "0.1.0"\n\n[dependencies]\npeer = { path = "../peer" }\n',
  );
  write(bad.file("src/nested/mod.rs"), "");
  write(bad.file("src/bad.ts"), "");
  write(bad.file("tests/integration.rs"), "");
  write(bad.file("__tests__/smoke.rs"), "fn main() {}\n");
  const peer = rustPkg("org/example/peer");
  workspaceCargo(["org/example/rust-bad", "org/example/peer"]);
  const messages = await lint("package-manifest", "", bad.probe);
  const text = messages.map((m) => m.message).join("\n");
  assert.match(text, /\[package\] name must be org-example-rust-bad/);
  assert.match(text, /must be flat|nested/);
  assert.match(text, /may only contain \.rs/);
  assert.match(text, /forbidden Rust layout directory tests/);
  assert.match(text, /declare \[\[test\]\]/);
  assert.match(text, /must use peer\.workspace = true/);
  void peer;
});
test("rust workspace and stray Cargo.toml homes are validated from root config", async () => {
  rustPkg("org/example/rust-good");
  write(
    path.join(root, "packages/org/orphan/Cargo.toml"),
    '[package]\nname = "orphan"\nversion = "0.0.0"\n',
  );
  workspaceCargo(["org/example/rust-good"]);
  const messages = await lint("package-manifest", "", path.join(root, "eslint.config.js"));
  const text = messages.map((m) => m.message).join("\n");
  assert.match(text, /must sit beside package\.json/);
  assert.ok(!text.includes("org-example-rust-good") || !text.includes("rust-good"));
});
test("crateOwnerPrefix and nested rust packages", async () => {
  const nested = rustPkg(
    "org/example/sample/window",
    '[package]\nname = "sample-window"\nversion = "0.1.0"\n',
  );
  workspaceCargo(["org/example/sample/window"]);
  const messages = await lint("package-manifest", "", nested.probe, ESLint, {
    crateOwnerPrefix: "org/example",
  });
  assert.equal(messages.length, 0, JSON.stringify(messages));
  nested.crate = "sample-window";
  const child = rustPkg(
    "org/example/sample/window/child",
    '[package]\nname = "sample-window-child"\nversion = "0.1.0"\n',
  );
  workspaceCargo(["org/example/sample/window", "org/example/sample/window/child"]);
  const childMessages = await lint("package-manifest", "", child.probe, ESLint, {
    crateOwnerPrefix: "org/example",
  });
  assert.equal(childMessages.length, 0, JSON.stringify(childMessages));
});
test("rust cargo privacy mirrors TypeScript boundaries", async () => {
  rustPkg(
    "org/example/privacy/app/_context",
    '[package]\nname = "org-example-privacy-app-_context"\nversion = "0.1.0"\n',
  );
  const consumer = rustPkg(
    "org/example/privacy/consumer",
    `[package]\nname = "org-example-privacy-consumer"\nversion = "0.1.0"\n\n[dependencies]\norg-example-privacy-app-_context = { workspace = true }\n`,
  );
  workspaceCargo([
    "org/example/privacy/app/_context",
    "org/example/privacy/consumer",
  ]);
  const messages = await lint("package-manifest", "", consumer.probe);
  assert.match(messages.map((m) => m.message).join("\n"), /protected to @-\/org\.example\.privacy\.app/);
});
test("root workspace.dependencies registry catalog entries do not require Rust packages", async () => {
  rustPkg("org/example/rust-catalog");
  workspaceCargo(
    ["org/example/rust-catalog"],
    `[workspace.dependencies]
serde = "1.0.219"

[workspace.dependencies.rex-link]
path = ".rex/link"`,
  );
  const messages = await lint("package-manifest", "", path.join(root, "eslint.config.js"));
  const text = messages.map((m) => m.message).join("\n");
  assert.ok(!text.includes("does not match a Rust package"), text);
  assert.equal(
    messages.filter((m) => m.message.includes("serde")).length,
    0,
    text,
  );
});
test("root workspace.dependencies under packagesDir must point at Rust packages", async () => {
  const dir = path.join(root, "packages/org/not-rust");
  json(path.join(dir, "package.json"), { name: "@-/org.not-rust", type: "module" });
  write(path.join(dir, "README.md"), "# @-/org.not-rust\n");
  rustPkg("org/example/rust-valid");
  write(
    path.join(root, "Cargo.toml"),
    `[workspace]
members = [
  "packages/org/example/rust-valid"
]

[workspace.dependencies.org-example-rust-valid]
path = "packages/org/example/rust-valid"

[workspace.dependencies.org-not-rust]
path = "packages/org/not-rust"
`,
  );
  const messages = await lint("package-manifest", "", path.join(root, "eslint.config.js"));
  assert.match(messages.map((m) => m.message).join("\n"), /org-not-rust.*Rust Flatcap package/);
});
test("member workspace=true requires a root key; catalog keys skip crate privacy", async () => {
  const user = rustPkg(
    "org/example/rust-user",
    `[package]
name = "org-example-rust-user"
version = "0.1.0"

[dependencies]
serde = { workspace = true }
time = "0.3"
`,
  );
  workspaceCargo(
    ["org/example/rust-user"],
    `[workspace.dependencies]
serde = "1.0.219"`,
  );
  const ok = await lint("package-manifest", "", user.probe);
  assert.equal(ok.length, 0, JSON.stringify(ok));
  write(
    user.file("Cargo.toml"),
    `[package]
name = "org-example-rust-user"
version = "0.1.0"

[dependencies]
missing-from-root = { workspace = true }
`,
  );
  const missing = await lint("package-manifest", "", user.probe);
  assert.match(
    missing.map((m) => m.message).join("\n"),
    /missing-from-root.*missing from root \[workspace\.dependencies\]/,
  );
});
function standaloneCargo(excludes, extra = "") {
  write(
    path.join(root, "Cargo.toml"),
    `[workspace]\nmembers = [\n  "packages/org/example/rust-member"\n]\nexclude = [${excludes
      .map((e) => `"${e}"`)
      .join(", ")}]\n\n[workspace.dependencies.org-example-rust-member]\npath = "packages/org/example/rust-member"\n${extra}`,
  );
}
const standaloneBody = (crate = "org-example-lints", extra = "") =>
  `[package]\nname = "${crate}"\nversion = "0.1.0"\n\n[workspace]\n${extra}`;
test("excluded standalone Cargo workspace is exempt from root members and dependencies", async () => {
  rustPkg("org/example/rust-member");
  const lints = rustPkg("org/example/lints-a", standaloneBody("org-example-lints-a"));
  standaloneCargo(["packages/org/example/lints-a"]);
  const messages = await lint("package-manifest", "", lints.probe);
  assert.equal(messages.length, 0, JSON.stringify(messages));
  const root_ = await lint("package-manifest", "", path.join(root, "eslint.config.js"));
  const rootText = root_.map((m) => m.message).join("\n");
  assert.ok(!rootText.includes("lints-a"), rootText);
  // Other package rules still apply.
  write(lints.file("src/nested/mod.rs"), "");
  const bad = await lint("package-manifest", "", lints.probe);
  assert.match(bad.map((m) => m.message).join("\n"), /src\/ must be flat/);
});
test("standalone workspace workspace=true resolves against its own workspace.dependencies", async () => {
  rustPkg("org/example/rust-member");
  const lints = rustPkg(
    "org/example/lints-b",
    `[package]\nname = "org-example-lints-b"\nversion = "0.1.0"\n\n[dependencies]\nserde = { workspace = true }\n\n[workspace]\n\n[workspace.dependencies]\nserde = "1"\n`,
  );
  standaloneCargo(["packages/org/example/lints-b"]);
  const ok = await lint("package-manifest", "", lints.probe);
  assert.equal(ok.length, 0, JSON.stringify(ok));
  write(
    lints.file("Cargo.toml"),
    `[package]\nname = "org-example-lints-b"\nversion = "0.1.0"\n\n[dependencies]\nserde = { workspace = true }\n\n[workspace]\n`,
  );
  const missing = await lint("package-manifest", "", lints.probe);
  assert.match(missing.map((m) => m.message).join("\n"), /serde.*own \[workspace\.dependencies\]/);
});
test("excluded package without [workspace] fails with a fix hint", async () => {
  rustPkg("org/example/rust-member");
  const lints = rustPkg("org/example/lints-c");
  standaloneCargo(["packages/org/example/lints-c"]);
  const messages = await lint("package-manifest", "", path.join(root, "eslint.config.js"));
  const text = messages.map((m) => m.message).join("\n");
  void lints;
  assert.match(text, /\[workspace\]\.exclude lists packages\/org\/example\/lints-c but .* has no \[workspace\]/);
  assert.match(text, /add a \[workspace\] table/);
});
test("package with [workspace] that is not excluded fails with a fix hint", async () => {
  rustPkg("org/example/rust-member");
  const lints = rustPkg("org/example/lints-d", standaloneBody("org-example-lints-d"));
  standaloneCargo([]);
  const messages = await lint("package-manifest", "", path.join(root, "eslint.config.js"));
  const text = messages.map((m) => m.message).join("\n");
  void lints;
  assert.match(text, /packages\/org\/example\/lints-d\/Cargo\.toml defines \[workspace\]; add "packages\/org\/example\/lints-d" to root \[workspace\]\.exclude/);
  assert.ok(!text.includes("[workspace].members must include packages/org/example/lints-d"), text);
});
test("stray Cargo.toml walk is unaffected by standalone workspaces", async () => {
  rustPkg("org/example/rust-member");
  rustPkg("org/example/lints-e", standaloneBody("org-example-lints-e"));
  write(
    path.join(root, "packages/org/orphan/Cargo.toml"),
    '[package]\nname = "orphan"\nversion = "0.0.0"\n',
  );
  standaloneCargo(["packages/org/example/lints-e", "packages/org/orphan"]);
  const messages = await lint("package-manifest", "", path.join(root, "eslint.config.js"));
  const text = messages.map((m) => m.message).join("\n");
  assert.match(text, /packages\/org\/orphan\/Cargo\.toml: Cargo\.toml with \[package\] must sit beside package\.json/);
  assert.ok(!text.includes("lints-e/Cargo.toml: Cargo.toml with"), text);
});
test("allowRustSrcSubfolders migration list must be removed once flat", async () => {
  const flat = rustPkg("org/example/rust-flat-migrate");
  workspaceCargo(["org/example/rust-flat-migrate"]);
  const messages = await lint("package-manifest", "", flat.probe, ESLint, {
    allowRustSrcSubfolders: ["org/example/rust-flat-migrate"],
  });
  assert.match(messages[0].message, /remove org\/example\/rust-flat-migrate from allowRustSrcSubfolders/);
});
test("crateNameSeparator supports both '-' (default) and '_' across package, workspace, deps, privacy, and collisions", async () => {
  function crateRepo(name, separator, files, extraSettings = {}) {
    const repo = layoutRoot(name, files, {
      crateOwnerPrefix: "org/example",
      ...(separator === undefined ? {} : { crateNameSeparator: separator }),
      ...extraSettings,
    });
    const packages = new Set(
      Object.keys(files)
        .filter((f) => f.startsWith("packages/") && f.endsWith("/package.json"))
        .map((f) => path.dirname(f)),
    );
    for (const dir of packages) {
      const loc = dir.slice("packages/".length);
      const pkgName = `@-/${loc
        .split("/")
        .map((s) => s.replace(/^[+@]/, ""))
        .join(".")}`;
      if (!files[`${dir}/package.json`]) continue;
      json(repo.file(`${dir}/package.json`), { name: pkgName, type: "module" });
      write(repo.file(`${dir}/README.md`), `# ${pkgName}\n`);
    }
    return repo;
  }

  const underscoreFiles = {
    "packages/org/example/app/modules/workspace-shell/package.json": "{}",
    "packages/org/example/app/modules/workspace-shell/Cargo.toml":
      '[package]\nname = "app_modules_workspace-shell"\nversion = "0.1.0"\n',
    "packages/org/example/app/modules/workspace-shell/src/lib.rs": "pub fn ok() {}\n",
    "packages/org/example/app/modules/workspace-shell/probe.ts": "export {};\n",
    "packages/org/example/app/modules/frame/core/package.json": "{}",
    "packages/org/example/app/modules/frame/core/Cargo.toml":
      '[package]\nname = "app_modules_frame_core"\nversion = "0.1.0"\n\n[dependencies]\napp_modules_workspace-shell = { workspace = true }\n',
    "packages/org/example/app/modules/frame/core/src/lib.rs": "pub fn ok() {}\n",
    "packages/org/example/app/modules/frame/core/probe.ts": "export {};\n",
    "Cargo.toml": `[workspace]
members = [
  "packages/org/example/app/modules/workspace-shell",
  "packages/org/example/app/modules/frame/core"
]

[workspace.dependencies.app_modules_workspace-shell]
path = "packages/org/example/app/modules/workspace-shell"

[workspace.dependencies.app_modules_frame_core]
path = "packages/org/example/app/modules/frame/core"
`,
  };

  // Passing with crateNameSeparator: "_"
  const underscoreOk = crateRepo("rust-sep-underscore-ok", "_", underscoreFiles);
  assert.deepEqual(await underscoreOk.messages("package-manifest"), []);
  assert.deepEqual(
    await underscoreOk.messages(
      "package-manifest",
      underscoreOk.file("packages/org/example/app/modules/frame/core/probe.ts"),
    ),
    [],
  );

  // Default (omitted) and explicit "-" reject "_" crate names and workspace keys.
  for (const [label, sep] of [
    ["default", undefined],
    ["dash", "-"],
  ]) {
    const rejected = crateRepo(`rust-sep-reject-${label}`, sep, underscoreFiles);
    const rootText = texts(await rejected.messages("package-manifest")).join("\n");
    assert.match(rootText, /\[workspace\.dependencies\]\.app_modules_workspace-shell crate name must be app-modules-workspace-shell/);
    assert.match(rootText, /\[workspace\.dependencies\]\.app_modules_frame_core crate name must be app-modules-frame-core/);
    assert.match(rootText, /\[package\] name must be app-modules-workspace-shell/);
    assert.match(rootText, /\[package\] name must be app-modules-frame-core/);
  }

  // With crateNameSeparator: "_", dash-joined names and missing dep keys fail, while package = rename passes.
  const underscoreBad = crateRepo("rust-sep-underscore-bad", "_", {
    "packages/org/example/app/modules/workspace-shell/package.json": "{}",
    "packages/org/example/app/modules/workspace-shell/Cargo.toml":
      '[package]\nname = "app-modules-workspace-shell"\nversion = "0.1.0"\n',
    "packages/org/example/app/modules/workspace-shell/src/lib.rs": "pub fn ok() {}\n",
    "packages/org/example/app/modules/workspace-shell/probe.ts": "export {};\n",
    "packages/org/example/app/modules/frame/core/package.json": "{}",
    "packages/org/example/app/modules/frame/core/Cargo.toml":
      '[package]\nname = "app_modules_frame_core"\nversion = "0.1.0"\n\n[dependencies]\napp-modules-workspace-shell = { workspace = true }\n',
    "packages/org/example/app/modules/frame/core/src/lib.rs": "pub fn ok() {}\n",
    "packages/org/example/app/modules/frame/core/probe.ts": "export {};\n",
    "packages/org/example/app/modules/renamed/package.json": "{}",
    "packages/org/example/app/modules/renamed/Cargo.toml":
      '[package]\nname = "app_modules_renamed"\nversion = "0.1.0"\n',
    "packages/org/example/app/modules/renamed/src/lib.rs": "pub fn ok() {}\n",
    "Cargo.toml": `[workspace]
members = [
  "packages/org/example/app/modules/workspace-shell",
  "packages/org/example/app/modules/frame/core",
  "packages/org/example/app/modules/renamed"
]

[workspace.dependencies.app-modules-workspace-shell]
path = "packages/org/example/app/modules/workspace-shell"

[workspace.dependencies.app_modules_frame_core]
path = "packages/org/example/app/modules/frame/core"

[workspace.dependencies.renamed_alias]
path = "packages/org/example/app/modules/renamed"
package = "app_modules_renamed"
`,
  });
  const badText = texts(await underscoreBad.messages("package-manifest")).join("\n");
  assert.match(badText, /\[workspace\.dependencies\]\.app-modules-workspace-shell crate name must be app_modules_workspace-shell/);
  assert.match(badText, /\[package\] name must be app_modules_workspace-shell/);
  assert.ok(!badText.includes("renamed_alias"), badText);
  const depBad = texts(
    await underscoreBad.messages(
      "package-manifest",
      underscoreBad.file("packages/org/example/app/modules/frame/core/probe.ts"),
    ),
  );
  assert.equal(depBad.length, 0, JSON.stringify(depBad));

  // Member workspace = true missing from root [workspace.dependencies]
  write(
    underscoreBad.file("packages/org/example/app/modules/frame/core/Cargo.toml"),
    '[package]\nname = "app_modules_frame_core"\nversion = "0.1.0"\n\n[dependencies]\napp_modules_workspace-shell = { workspace = true }\n',
  );
  const missingDepText = texts(
    await underscoreBad.messages(
      "package-manifest",
      underscoreBad.file("packages/org/example/app/modules/frame/core/probe.ts"),
    ),
  ).join("\n");
  assert.match(missingDepText, /app_modules_workspace-shell is missing from root \[workspace\.dependencies\]/);

  // Explicit "-" works for dash-joined names with segment-internal "-"
  const dashOk = crateRepo("rust-sep-dash-ok", "-", {
    "packages/org/example/app/modules/workspace-shell/package.json": "{}",
    "packages/org/example/app/modules/workspace-shell/Cargo.toml":
      '[package]\nname = "app-modules-workspace-shell"\nversion = "0.1.0"\n',
    "packages/org/example/app/modules/workspace-shell/src/lib.rs": "pub fn ok() {}\n",
    "Cargo.toml": `[workspace]
members = ["packages/org/example/app/modules/workspace-shell"]

[workspace.dependencies.app-modules-workspace-shell]
path = "packages/org/example/app/modules/workspace-shell"
`,
  });
  assert.deepEqual(await dashOk.messages("package-manifest"), []);

  // Privacy and library-name collision checks work with crateNameSeparator: "_"
  const privacyAndCollision = crateRepo("rust-sep-underscore-privacy", "_", {
    "packages/org/example/privacy/app/_context/package.json": "{}",
    "packages/org/example/privacy/app/_context/Cargo.toml":
      '[package]\nname = "privacy_app__context"\nversion = "0.1.0"\n',
    "packages/org/example/privacy/app/_context/src/lib.rs": "pub fn ok() {}\n",
    "packages/org/example/privacy/consumer/package.json": "{}",
    "packages/org/example/privacy/consumer/Cargo.toml":
      '[package]\nname = "privacy_consumer"\nversion = "0.1.0"\n\n[dependencies]\nprivacy_app__context = { workspace = true }\n',
    "packages/org/example/privacy/consumer/src/lib.rs": "pub fn ok() {}\n",
    "packages/org/example/privacy/consumer/probe.ts": "export {};\n",
    "packages/org/example/foo/bar/package.json": "{}",
    "packages/org/example/foo/bar/Cargo.toml":
      '[package]\nname = "foo_bar"\nversion = "0.1.0"\n',
    "packages/org/example/foo/bar/src/lib.rs": "pub fn ok() {}\n",
    "packages/org/example/foo-bar/package.json": "{}",
    "packages/org/example/foo-bar/Cargo.toml":
      '[package]\nname = "foo-bar"\nversion = "0.1.0"\n',
    "packages/org/example/foo-bar/src/lib.rs": "pub fn ok() {}\n",
    "Cargo.toml": `[workspace]
members = [
  "packages/org/example/privacy/app/_context",
  "packages/org/example/privacy/consumer",
  "packages/org/example/foo/bar",
  "packages/org/example/foo-bar"
]

[workspace.dependencies.privacy_app__context]
path = "packages/org/example/privacy/app/_context"

[workspace.dependencies.privacy_consumer]
path = "packages/org/example/privacy/consumer"

[workspace.dependencies.foo_bar]
path = "packages/org/example/foo/bar"

[workspace.dependencies.foo-bar]
path = "packages/org/example/foo-bar"
`,
  });
  const privacyText = texts(
    await privacyAndCollision.messages(
      "package-manifest",
      privacyAndCollision.file("packages/org/example/privacy/consumer/probe.ts"),
    ),
  ).join("\n");
  assert.match(privacyText, /protected to @-\/org\.example\.privacy\.app/);
  const collisionText = texts(await privacyAndCollision.messages("package-manifest")).join("\n");
  assert.match(collisionText, /crate library name collides with/);
});
function layoutRoot(name, files, settings = {}) {
  const dir = path.join(root, name);
  json(path.join(dir, "package.json"), { private: true, type: "module", workspaces: ["packages/*"] });
  const config = write(path.join(dir, "eslint.config.js"), "export default [];\n");
  for (const [file, text] of Object.entries(files)) write(path.join(dir, file), text);
  const options = { rootDir: dir, ...settings };
  return {
    dir,
    config,
    file: (relative) => path.join(dir, relative),
    messages: (rule, file = config, code = "") => lint(rule, code, file, ESLint, options),
  };
}
const texts = (messages) => messages.map((m) => m.message);

test("no-unpackaged-files reports tracked paths with no package.json ancestor", async () => {
  const repo = layoutRoot("layout-unpackaged", {
    "packages/org/app/package.json": "{}",
    "packages/org/app/README.md": "ok",
    "packages/org/app/@assets/logo.png": "ok",
    "packages/org/app/nested/deep/file.txt": "ok",
    "packages/README.md": "stray",
    "packages/org/loose.rs": "stray",
    "packages/org/folder/notes.md": "stray",
    "apps/web/index.html": "outside packagesDir",
  });
  const messages = await repo.messages("no-unpackaged-files");
  assert.deepEqual(
    messages.map((m) => m.messageId),
    ["unpackagedFile", "unpackagedFile", "unpackagedFile"],
  );
  const text = texts(messages).join("\n");
  for (const file of ["packages/README.md", "packages/org/loose.rs", "packages/org/folder/notes.md"])
    assert.ok(text.includes(file), text);
  assert.ok(!text.includes("org/app/"), text);
  assert.ok(!text.includes("apps/web"), text);
});
test("no-unpackaged-files honours allowUnpackagedPaths and only runs from the root lint", async () => {
  const files = {
    "packages/org/app/package.json": "{}",
    "packages/legacy/old/file.rs": "migrating",
    "packages/org/stray.md": "stray",
  };
  const repo = layoutRoot("layout-unpackaged-allow", files, {
    allowUnpackagedPaths: ["packages/legacy"],
  });
  const text = texts(await repo.messages("no-unpackaged-files")).join("\n");
  assert.match(text, /packages\/org\/stray\.md/);
  assert.ok(!text.includes("legacy"), text);
  // A source file inside a package does not run the repository walk.
  await expect("no-unpackaged-files", "", [], repo.file("packages/org/app/impl.ts"), ESLint, {
    rootDir: repo.dir,
  });
});
test("no-unpackaged-files lists tracked files only inside a Git repository", async () => {
  const repo = layoutRoot("layout-unpackaged-git", {
    "packages/org/app/package.json": "{}",
    "packages/org/tracked.md": "tracked",
    "packages/org/untracked.md": "untracked",
  });
  execFileSync("git", ["init", "-q"], { cwd: repo.dir });
  execFileSync("git", ["add", "packages/org/app/package.json", "packages/org/tracked.md"], {
    cwd: repo.dir,
  });
  const text = texts(await repo.messages("no-unpackaged-files")).join("\n");
  assert.match(text, /packages\/org\/tracked\.md/);
  assert.ok(!text.includes("untracked.md"), text);
});
test("no-unpackaged-files passes a fully packaged tree and ignores node_modules", async () => {
  const repo = layoutRoot("layout-unpackaged-clean", {
    "packages/org/app/package.json": "{}",
    "packages/org/app/+.ts": "",
    "packages/node_modules/dep/index.js": "ignored",
  });
  assert.deepEqual(await repo.messages("no-unpackaged-files"), []);
});

test("component-packages requires TypeScript in component folders to live in subpackages", async () => {
  const repo = layoutRoot("layout-components", {
    "packages/org/ui/components/button/package.json": "{}",
    "packages/org/ui/components/button/+.ts": "",
    "packages/org/ui/components/button/styles/theme.ts": "",
    "packages/org/ui/components/loose.tsx": "",
    "packages/org/ui/components/group/loose.ts": "",
    "packages/org/routes/_components/+.ts": "",
    "packages/org/ui/components/@assets/x.ts": "",
    "packages/org/__tests__/fixtures/components/helper.ts": "",
    "packages/org/ui/components/readme.md": "",
    "packages/org/ui/package.json": "{}",
  });
  for (const [file, expected] of [
    ["packages/org/ui/components/button/+.ts", []],
    ["packages/org/ui/components/button/styles/theme.ts", []],
    ["packages/org/ui/components/loose.tsx", ["componentSource"]],
    ["packages/org/ui/components/group/loose.ts", ["componentSource"]],
    ["packages/org/routes/_components/+.ts", ["componentSource"]],
    ["packages/org/ui/components/@assets/x.ts", []],
    ["packages/org/__tests__/fixtures/components/helper.ts", []],
  ])
    assert.deepEqual(
      (await repo.messages("component-packages", repo.file(file))).map((m) => m.messageId),
      expected,
      file,
    );
});
test("component-packages rejects a package.json on a component folder itself", async () => {
  const repo = layoutRoot("layout-components-group", {
    "packages/org/ui/components/package.json": "{}",
    "packages/org/ui/components/button/package.json": "{}",
    "packages/org/other/_components/package.json": "{}",
    "packages/org/ui/__tests__/fixtures/components/package.json": "{}",
  });
  const messages = await repo.messages("component-packages");
  assert.deepEqual(
    messages.map((m) => m.messageId),
    ["componentGroupPackage", "componentGroupPackage"],
  );
  const text = texts(messages).join("\n");
  assert.match(text, /packages\/org\/ui\/components\/package\.json/);
  assert.match(text, /packages\/org\/other\/_components\/package\.json/);
  assert.ok(!text.includes("button"), text);
});
test("component-packages roots and folder names are settings", async () => {
  const files = {
    "apps/web/components/button.tsx": "",
    "apps/web/components/package.json": "{}",
    "www/site/_components/hero.ts": "",
    "packages/org/ui/components/loose.ts": "",
    "packages/org/ui/parts/loose.ts": "",
  };
  const defaults = layoutRoot("layout-components-default", files);
  assert.deepEqual(await defaults.messages("component-packages", defaults.file("apps/web/components/button.tsx")), []);
  assert.deepEqual(await defaults.messages("component-packages"), []);
  assert.deepEqual(
    (await defaults.messages("component-packages", defaults.file("packages/org/ui/components/loose.ts"))).map(
      (m) => m.messageId,
    ),
    ["componentSource"],
  );
  const widened = layoutRoot("layout-components-widened", files, {
    componentRoots: ["apps", "packages", "www"],
    componentFolders: ["components", "_components", "parts"],
  });
  for (const file of [
    "apps/web/components/button.tsx",
    "www/site/_components/hero.ts",
    "packages/org/ui/parts/loose.ts",
  ])
    assert.deepEqual(
      (await widened.messages("component-packages", widened.file(file))).map((m) => m.messageId),
      ["componentSource"],
      file,
    );
  assert.deepEqual(
    (await widened.messages("component-packages")).map((m) => m.messageId),
    ["componentGroupPackage"],
  );
});

test("npm tarball contains all runtime files and no monorepo-only imports", () => {
  const dir = fileURLToPath(new URL("../npm/eslint-plugin-flatcap", import.meta.url));
  const output = JSON.parse(
    execFileSync("npm", ["pack", "--dry-run", "--json"], { cwd: dir, encoding: "utf8" }),
  );
  const files = output[0].files.map((entry) => entry.path);
  for (const file of [
    "src/index.js",
    "src/index.d.ts",
    "src/rules.js",
    "src/workspace.js",
    "src/rust.js",
    "src/layout.js",
    "README.md",
    "LICENSE",
    "NOTICE",
  ])
    assert.ok(files.includes(file), file);
  assert.ok(!files.some((file) => file.startsWith("tests/")));
});

test("published types work without ESLint and are assignable to an ESLint flat config", () => {
  const require = createRequire(import.meta.url);
  const tsc = require.resolve("typescript/bin/tsc");
  const declaration = fileURLToPath(
    new URL("../npm/eslint-plugin-flatcap/src/index.js", import.meta.url),
  );
  const isolated = write(
    path.join(root, "typecheck.mts"),
    `import plugin, { type FlatcapSettings } from ${JSON.stringify(declaration)}; const config: { jsPlugins: string[] } = plugin.configs.oxlint; const settings: FlatcapSettings = { crateNameSeparator: "_", crateOwnerPrefix: "dev/improve" }; const dashSettings: FlatcapSettings = { crateNameSeparator: "-" }; void config; void settings; void dashSettings;`,
  );
  execFileSync(
    process.execPath,
    [tsc, "--noEmit", "--module", "nodenext", "--target", "es2022", isolated],
    { encoding: "utf8" },
  );
  const eslintTypes = path.join(
    path.dirname(require.resolve("eslint/package.json")),
    "lib/types/index.d.ts",
  );
  write(
    isolated,
    `import plugin from ${JSON.stringify(declaration)}; import type { Linter } from ${JSON.stringify(eslintTypes)}; const config: Linter.Config = plugin.configs.recommended; void config;`,
  );
  execFileSync(
    process.execPath,
    [tsc, "--noEmit", "--module", "nodenext", "--target", "es2022", isolated],
    { encoding: "utf8" },
  );
});
