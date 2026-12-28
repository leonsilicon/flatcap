import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { after, test } from "node:test";
import { execFileSync, spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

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
const nestedProtected = pkg("org/example/app/_parts/key");
const deeplyProtected = pkg("org/example/app/_parts/key/_helpers");
const detached = pkg("org/example/app/+entry");
const detachedChild = pkg("org/example/app/+entry/child");
const child = pkg("org/example/app/child");
const wrapper = pkg("com/npmjs/example", { imports: {}, dependencies: { example: "catalog:" } });

/** The flatcap binary under test: FLATCAP_BINARY, else this repository's release build. */
const binary =
  process.env.FLATCAP_BINARY ?? fileURLToPath(new URL("../target/release/flatcap", import.meta.url));
assert.ok(fs.existsSync(binary), `${binary} is missing: run cargo build --release first`);
/**
 * Writes code at file, runs `flatcap check` on it with the settings, and returns the findings of the
 * rules under test (a rule name, or an object whose keys are `flatcap/<rule>`).
 */
async function lint(rule, code, file = app.file(), settings = {}) {
  const rules = typeof rule === "string" ? [`flatcap/${rule}`] : Object.keys(rule);
  const existed = fs.existsSync(file);
  const previous = existed ? fs.readFileSync(file) : null;
  write(file, code);
  try {
    const run = spawnSync(
      binary,
      ["check", "--cwd", root, "--settings", JSON.stringify(settings), "--format", "json", file],
      { encoding: "utf8", maxBuffer: 1 << 26 },
    );
    assert.ok(run.status === 0 || run.status === 1, run.stderr);
    return JSON.parse(run.stdout).filter((m) => rules.includes(m.ruleId));
  } finally {
    if (existed) fs.writeFileSync(file, previous);
    else fs.rmSync(file);
  }
}
async function expect(rule, code, ids, file, settings) {
  const messages = await lint(rule, code, file, settings);
  assert.deepEqual(
    messages.map((m) => m.messageId),
    ids,
    JSON.stringify(messages),
  );
}

{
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
    test(`relative syntax ${code}`, () =>
      expect("no-relative-imports", code, ["relativeImport"], app.file()));
  test(`dynamic unknown imports do not crash`, () =>
    expect(
      "no-relative-imports",
      "import(variable); require(variable); import(`./${variable}`);",
      [],
      app.file(),
    ));
  test(`comments and strings are not imports`, () =>
    expect(
      "no-relative-imports",
      'const text = \'import "./x"\'; // import "./x"',
      [],
      app.file(),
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
  await expect("no-relative-imports", 'import "./x";', [], app.file("src/screen.tsx"), {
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
test("every protected segment on the way to a package applies", async () => {
  const rule = "no-encapsulation-violating-imports";
  for (const file of [app.file(), child.file(), nestedProtected.file()])
    await expect(rule, `import "${nestedProtected.name}";`, [], file);
  await expect(rule, `import "${nestedProtected.name}";`, ["internalImport"], other.file());
  await expect(rule, `import "${deeplyProtected.name}";`, [], nestedProtected.file());
  // Inside app, but not inside _parts/key, which _helpers belongs to.
  await expect(rule, `import "${deeplyProtected.name}";`, ["internalImport"], child.file());
});
test("a double underscore marks script files, never folders", async () => {
  const folder = pkg("org/example/scripts/__parts/key");
  const messages = await lint("package-name", "", folder.file());
  assert.deepEqual(messages.map((m) => m.messageId), ["scriptPrefixedFolder"]);
  assert.match(messages[0].message, /Rename folder __parts to _parts/);
  // It still starts with an underscore, so it stays protected until it is renamed.
  await expect(
    "no-encapsulation-violating-imports",
    `import "${folder.name}";`,
    ["internalImport"],
    other.file(),
  );
  // The test tools' own folder names are not Flatcap's to rename.
  await expect("package-name", "", [], pkg("org/example/app/__tests__").file());

  const scripts = pkg("org/example/bins", {
    bin: { _build: "./_build.ts", gen: "./__gen.ts" },
  });
  for (const name of ["_build.ts", "__gen.ts"])
    fs.chmodSync(write(scripts.file(name), "#!/usr/bin/env node\n"), 0o755);
  const [{ message }] = await lint("package-manifest", "", scripts.file());
  assert.match(message, /bin\[gen\] must not register \.\/__gen\.ts/);
  assert.ok(!message.includes("bin[_build]"), message);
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
    `import "one"; import "two/subpath"; import "three"; import "four"; import "node:fs"; import "fs"; import "bun:test"; import "bun:ffi"; import "bun:jsc"; import "bun:sqlite"; import "${deps.name}";`,
    [],
    deps.file(),
  );
  await expect(
    "no-undeclared-dependencies",
    'import "missing/subpath";',
    ["undeclaredDependency"],
    deps.file(),
  );
  await expect(
    "no-undeclared-dependencies",
    'import "bun:nothing";',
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
test("unlisted scripts require shebangs and executable mode", async () => {
  const file = write(app.file("__build.ts"), "console.log(1);");
  fs.chmodSync(file, 0o644);
  await expect(
    "private-script-files",
    "console.log(1);",
    process.platform === "win32" ? ["missingShebang"] : ["notExecutable", "missingShebang"],
    file,
  );
  fs.chmodSync(file, 0o755);
  await expect("private-script-files", "#!/usr/bin/env node\nconsole.log(1);", [], file);
});
test("unlisted scripts cannot export, but can declare a TypeScript module marker", async () => {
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
  // Its own protected descendants are the package's implementation; other children are packages of their own.
  await expect(rule, 'export { value } from "@-/org.example.app._context";', [], app.file());
  await expect(rule, 'import { value } from "@-/org.example.app._parts.key"; export { value };', [], app.file());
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
test("repeat checks and manifest edits never suppress diagnostics", async () => {
  const target = pkg("org/repeated", { name: "wrong" });
  for (let i = 0; i < 2; i++)
    assert.equal((await lint("package-name-matches-path", "", target.file())).length, 1);
  json(target.file("package.json"), { ...target.manifest, name: "@-/org.repeated" });
  assert.equal((await lint("package-name-matches-path", "", target.file())).length, 0);
  json(target.file("package.json"), { ...target.manifest, name: "wrong-again" });
  assert.equal((await lint("package-name-matches-path", "", target.file())).length, 1);
});
test("non-Haniverse paths and custom roots/scopes are supported", async () => {
  const custom = path.join(root, "custom");
  const dir = path.join(custom, "modules/net/example/lib");
  json(path.join(dir, "package.json"), { name: "@example/net.example.lib" });
  await expect("package-name-matches-path", "", [], path.join(dir, "impl.ts"), {
    rootDir: custom,
    packagesDir: "modules",
    scope: "@example",
  });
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
  const messages = await lint("package-manifest", "", nested.probe, {
    crateOwnerPrefix: "org/example",
  });
  assert.equal(messages.length, 0, JSON.stringify(messages));
  nested.crate = "sample-window";
  const child = rustPkg(
    "org/example/sample/window/child",
    '[package]\nname = "sample-window-child"\nversion = "0.1.0"\n',
  );
  workspaceCargo(["org/example/sample/window", "org/example/sample/window/child"]);
  const childMessages = await lint("package-manifest", "", child.probe, {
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
  const messages = await lint("package-manifest", "", flat.probe, {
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
    messages: (rule, file = config, code = "") => lint(rule, code, file, options),
  };
}
const texts = (messages) => messages.map((m) => m.message);

/** A manifest for the graph rules: a name for its path, and the workspace packages it depends on. */
const manifest = (location, dependencies = [], field = "dependencies") =>
  JSON.stringify({
    name: `@-/${location.split("/").map((s) => s.replace(/^\+/, "")).join(".")}`,
    type: "module",
    [field]: Object.fromEntries(dependencies.map((d) => [`@-/${d}`, "workspace:*"])),
  });
const graphRepo = (name, packages, settings, files = {}) =>
  layoutRoot(
    name,
    {
      ...Object.fromEntries(
        Object.entries(packages).map(([location, dependencies]) => [
          `packages/${location}/package.json`,
          manifest(location, dependencies),
        ]),
      ),
      ...files,
    },
    settings,
  );
const reportedFiles = (repo, messages) => messages.map((m) => path.relative(repo.dir, m.file));

test("no-dependency-cycles reports each cyclic group once, with its shortest cycle", async () => {
  const packages = {
    "org/a": ["org.b"],
    "org/b": ["org.c"],
    "org/c": ["org.a", "org.b"],
    "org/leaf": [],
    "org/user": ["org.a", "org.leaf"],
    "org/x": ["org.y"],
    "org/y": ["org.x"],
  };
  const repo = graphRepo("graph-cycles", packages);
  const messages = await repo.messages("no-dependency-cycles");
  assert.deepEqual(reportedFiles(repo, messages), [
    "packages/org/b/package.json",
    "packages/org/x/package.json",
  ]);
  assert.match(messages[0].message, /3 packages .* shortest is @-\/org\.b -> @-\/org\.c -> @-\/org\.b\./);
  assert.match(messages[1].message, /each other: @-\/org\.x -> @-\/org\.y -> @-\/org\.x\./);

  const allowed = graphRepo("graph-cycles-allowed", packages, {
    allowDependencyCycles: ["org/c", "org/x"],
  });
  assert.deepEqual(await allowed.messages("no-dependency-cycles"), []);
  // A file inside a package does not run the workspace check.
  assert.deepEqual(await repo.messages("no-dependency-cycles", repo.file("packages/org/a/a.ts")), []);
});
test("no-dependency-cycles ignores devDependencies, which tests use both ways", async () => {
  const repo = graphRepo("graph-dev-cycles", { "org/a": ["org.testing"] }, undefined, {
    "packages/org/testing/package.json": manifest("org/testing", ["org.a"], "devDependencies"),
  });
  assert.deepEqual(await repo.messages("no-dependency-cycles"), []);
});
test("no-dependency-cycles reports Rust packages whose tests use each other", async () => {
  const list = (names) => Object.fromEntries(names.map((name) => [`@-/${name}`, "workspace:*"]));
  const rust = (location, dependencies, tests = {}) => ({
    [`packages/${location}/package.json`]: JSON.stringify({
      ...JSON.parse(manifest(location, [])),
      cargo: { dependencies: list(dependencies), ...tests },
    }),
  });
  const files = {
    // a's tests use helper, which uses a.
    ...rust("org/a", [], { "dev-dependencies": list(["org.helper"]) }),
    ...rust("org/helper", ["org.a"]),
    // The same on one platform only.
    ...rust("org/b", [], { target: { "cfg(unix)": { "dev-dependencies": list(["org.c"]) } } }),
    ...rust("org/c", ["org.b"]),
    // A cycle in the code, which their tests are also in.
    ...rust("org/x", ["org.y"], { "dev-dependencies": list(["org.y"]) }),
    ...rust("org/y", ["org.x"]),
    // Tests that use a package which does not use theirs.
    ...rust("org/user", ["org.a"], { "dev-dependencies": list(["org.c"]) }),
  };
  const repo = graphRepo("graph-rust-test-cycles", {}, { crate: { name: "demo" } }, files);
  const messages = await repo.messages("no-dependency-cycles");
  const shown = messages.map((m) => m.message).sort();
  assert.equal(shown.length, 3, shown.join("\n"));
  assert.match(shown[0], /@-\/org\.a -> @-\/org\.helper -> @-\/org\.a\. Only their tests close the cycle/);
  assert.match(shown[1], /@-\/org\.b -> @-\/org\.c -> @-\/org\.b\. Only their tests close the cycle/);
  assert.match(shown[2], /@-\/org\.x -> @-\/org\.y -> @-\/org\.x\. Move what they share/);

  const allowed = graphRepo(
    "graph-rust-test-cycles-allowed",
    {},
    { crate: { name: "demo" }, allowDependencyCycles: ["org/a", "org/b", "org/x"] },
    files,
  );
  assert.deepEqual(await allowed.messages("no-dependency-cycles"), []);
});
test("no-needlessly-public-packages reports packages only their parent uses", async () => {
  const packages = {
    "org/app": ["org.app.only", "org.app.shared", "org.app._marked", "org.app.tree"],
    "org/app/_marked": [],
    "org/app/only": [],
    "org/app/sibling": ["org.app.only"],
    "org/app/shared": [],
    "org/app/unused": [],
    // Marking a folder protects what is inside it, so a use of tree/leaf from outside counts for tree.
    "org/app/tree": [],
    "org/app/tree/leaf": [],
    // Detached packages may not import protected ones.
    "org/app/+entry": ["org.app.for-entry"],
    "org/app/for-entry": [],
    "org/other": ["org.app.shared", "org.app.tree.leaf", "org.app.sibling"],
  };
  const rule = "no-needlessly-public-packages";
  const repo = graphRepo("graph-public", packages);
  const messages = await repo.messages(rule);
  assert.deepEqual(reportedFiles(repo, messages), ["packages/org/app/only/package.json"]);
  assert.match(messages[0].message, /only packages inside @-\/org\.app use @-\/org\.app\.only: rename its folder to _only/);

  const allowed = graphRepo("graph-public-allowed", packages, { publicPackages: ["org/app"] });
  assert.deepEqual(await allowed.messages(rule), []);
});
test("no-needlessly-public-packages reports the outermost package of a tree", async () => {
  const repo = graphRepo("graph-public-outermost", {
    "org/app": ["org.app.tree"],
    "org/app/tree": ["org.app.tree.leaf"],
    "org/app/tree/leaf": [],
  });
  const messages = await repo.messages("no-needlessly-public-packages");
  assert.deepEqual(reportedFiles(repo, messages), ["packages/org/app/tree/package.json"]);
});
test("no-needlessly-public-packages counts apps, crates and the root's own files as users", async () => {
  const rule = "no-needlessly-public-packages";
  const packages = {
    "org/app": ["org.app.a", "org.app.b", "org.app.c"],
    "org/app/a": [],
    "org/app/b": [],
    "org/app/c": [],
  };
  const repo = graphRepo("graph-public-users", packages, undefined, {
    "apps/web/package.json": JSON.stringify({ name: "web", dependencies: { "@-/org.app.a": "workspace:*" } }),
    "vite.config.ts": 'import config from "@-/org.app.b/config";\n',
  });
  // The root manifest lists packages to install them, which is not a use.
  json(repo.file("package.json"), {
    private: true,
    type: "module",
    workspaces: ["packages/*"],
    devDependencies: { "@-/org.app.a": "workspace:*", "@-/org.app.c": "workspace:*" },
  });
  assert.deepEqual(reportedFiles(repo, await repo.messages(rule)), ["packages/org/app/c/package.json"]);

  const crate = (name, dependencies = "") =>
    `[package]\nname = "${name}"\nversion = "0.1.0"\n\n${dependencies}`;
  const rust = graphRepo(
    "graph-public-crates",
    { "org/app": [], "org/app/a": [], "org/app/b": [], "org/other": [] },
    undefined,
    {
      "Cargo.toml":
        '[workspace]\nmembers = ["packages/org/**"]\n\n[workspace.dependencies]\nrenamed = { path = "packages/org/app/a", package = "org-app-a" }\norg-app-b = { path = "packages/org/app/b" }\n',
      "packages/org/app/Cargo.toml": crate(
        "org-app",
        "[dependencies]\nrenamed = { workspace = true }\norg-app-b = { workspace = true }\n",
      ),
      "packages/org/app/a/Cargo.toml": crate("org-app-a"),
      "packages/org/app/b/Cargo.toml": crate("org-app-b"),
      "packages/org/other/Cargo.toml": crate(
        "org-other",
        "[target.'cfg(unix)'.dev-dependencies]\norg-app-b = { workspace = true }\n",
      ),
    },
  );
  assert.deepEqual(reportedFiles(rust, await rust.messages(rule)), ["packages/org/app/a/package.json"]);
});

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
  await expect("no-unpackaged-files", "", [], repo.file("packages/org/app/impl.ts"), {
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

test("custom [lib].path at crate root (+ .rs) works without rustEntryPath", async () => {
  const repo = layoutRoot("rust-custom-root-lib", {
    "packages/org/example/mixed/package.json": JSON.stringify({
      name: "@-/org.example.mixed",
      type: "module",
      imports: { "#impl": "./impl.ts" },
      exports: { ".": "./+.ts" },
    }),
    "packages/org/example/mixed/README.md": "# @-/org.example.mixed\n",
    "packages/org/example/mixed/+.ts": 'export { value } from "#impl";\n',
    "packages/org/example/mixed/impl.ts": "export const value = 1;\n",
    "packages/org/example/mixed/Cargo.toml": `[package]
name = "org-example-mixed"
version = "0.1.0"

[lib]
path = "+.rs"

[[test]]
name = "integration"
path = "__tests__/integration.rs"
`,
    "packages/org/example/mixed/+.rs": "mod helper;\npub fn ok() { helper::go(); }\n",
    "packages/org/example/mixed/helper.rs": "pub fn go() {}\n",
    "packages/org/example/mixed/__tests__/integration.rs": "fn main() {}\n",
    "packages/org/example/mixed/generated/bindings.rs": "// generated\n",
    "packages/org/example/mixed/android/bridge.rs": "// android\n",
    "packages/org/example/mixed/@assets/sample.rs": "// asset\n",
    // Child package directory containing its own Rust files must be ignored by parent's flatness check.
    "packages/org/example/mixed/child/package.json": JSON.stringify({
      name: "@-/org.example.mixed.child",
      type: "module",
    }),
    "packages/org/example/mixed/child/README.md": "# @-/org.example.mixed.child\n",
    "packages/org/example/mixed/child/Cargo.toml": `[package]
name = "org-example-mixed-child"
version = "0.1.0"

[lib]
path = "+.rs"
`,
    "packages/org/example/mixed/child/+.rs": "pub fn child() {}\n",
    "Cargo.toml": `[workspace]
members = [
  "packages/org/example/mixed",
  "packages/org/example/mixed/child"
]

[workspace.dependencies.org-example-mixed]
path = "packages/org/example/mixed"

[workspace.dependencies.org-example-mixed-child]
path = "packages/org/example/mixed/child"
`,
  });
  assert.deepEqual(await repo.messages("package-manifest"), []);
});

test("custom [lib].path in a subdirectory works without rustEntryPath", async () => {
  const repo = layoutRoot("rust-custom-subdir-lib", {
    "packages/org/example/custom/package.json": JSON.stringify({
      name: "@-/org.example.custom",
      type: "module",
    }),
    "packages/org/example/custom/README.md": "# @-/org.example.custom\n",
    "packages/org/example/custom/Cargo.toml": `[package]
name = "org-example-custom"
version = "0.1.0"

[lib]
path = "rust/entry.rs"
`,
    "packages/org/example/custom/rust/entry.rs": "mod helper;\n",
    "packages/org/example/custom/rust/helper.rs": "pub fn go() {}\n",
    "Cargo.toml": `[workspace]
members = ["packages/org/example/custom"]

[workspace.dependencies.org-example-custom]
path = "packages/org/example/custom"
`,
  });
  assert.deepEqual(await repo.messages("package-manifest"), []);

  // Nested subfolder inside rust/ is rejected unless allowRustSrcSubfolders lists it.
  write(repo.file("packages/org/example/custom/rust/nested/sub.rs"), "pub fn x() {}\n");
  const badText = texts(await repo.messages("package-manifest")).join("\n");
  assert.match(badText, /rust rust\/ must be flat; remove subdirectory rust\/nested/);

  const allowed = await lint("package-manifest", "", repo.config, {
    rootDir: repo.dir,
    allowRustSrcSubfolders: ["org/example/custom"],
  });
  assert.deepEqual(allowed, []);
});

test("bin-only crate with [[bin]] path at crate root works without rustEntryPath", async () => {
  const repo = layoutRoot("rust-bin-only-root", {
    "packages/org/example/tool/package.json": JSON.stringify({
      name: "@-/org.example.tool",
      type: "module",
    }),
    "packages/org/example/tool/README.md": "# @-/org.example.tool\n",
    "packages/org/example/tool/Cargo.toml": `[package]
name = "org-example-tool"
version = "0.1.0"

[[bin]]
name = "tool"
path = "_tool.rs"
`,
    "packages/org/example/tool/_tool.rs": "mod helper;\nfn main() { helper::run(); }\n",
    "packages/org/example/tool/helper.rs": "pub fn run() {}\n",
    "Cargo.toml": `[workspace]
members = ["packages/org/example/tool"]

[workspace.dependencies.org-example-tool]
path = "packages/org/example/tool"
`,
  });
  assert.deepEqual(await repo.messages("package-manifest"), []);
});

test("stray src/ and nested .rs subfolders are rejected for crate-root [lib] path", async () => {
  const repo = layoutRoot("rust-root-violations", {
    "packages/org/example/bad-root/package.json": JSON.stringify({
      name: "@-/org.example.bad-root",
      type: "module",
    }),
    "packages/org/example/bad-root/README.md": "# @-/org.example.bad-root\n",
    "packages/org/example/bad-root/Cargo.toml": `[package]
name = "org-example-bad-root"
version = "0.1.0"

[lib]
path = "+.rs"
`,
    "packages/org/example/bad-root/+.rs": "pub fn ok() {}\n",
    "packages/org/example/bad-root/src/old.rs": "pub fn old() {}\n",
    "packages/org/example/bad-root/submod/inner.rs": "pub fn inner() {}\n",
    "Cargo.toml": `[workspace]
members = ["packages/org/example/bad-root"]

[workspace.dependencies.org-example-bad-root]
path = "packages/org/example/bad-root"
`,
  });
  const text = texts(await repo.messages("package-manifest")).join("\n");
  assert.match(text, /remove src\/; Rust sources live at the package root/);
  assert.match(text, /rust sources must be flat; remove subdirectory submod/);

  // Listing in allowRustSrcSubfolders suppresses the nested subfolder error (stray src/ still reported).
  const allowedText = texts(
    await lint("package-manifest", "", repo.config, {
      rootDir: repo.dir,
      allowRustSrcSubfolders: ["org/example/bad-root"],
    }),
  ).join("\n");
  assert.match(allowedText, /remove src\/; Rust sources live at the package root/);
  assert.ok(!allowedText.includes("remove subdirectory submod"), allowedText);

  // Once the nested subfolder is gone, allowRustSrcSubfolders must be cleaned up.
  fs.rmSync(repo.file("packages/org/example/bad-root/submod"), { recursive: true, force: true });
  fs.rmSync(repo.file("packages/org/example/bad-root/src"), { recursive: true, force: true });
  const staleAllow = texts(
    await lint("package-manifest", "", repo.config, {
      rootDir: repo.dir,
      allowRustSrcSubfolders: ["org/example/bad-root"],
    }),
  ).join("\n");
  assert.match(
    staleAllow,
    /remove org\/example\/bad-root from allowRustSrcSubfolders; rust sources are already flat/,
  );
});

test("rustEntryPath enforces [lib] path and bin-only target directory", async () => {
  const repo = layoutRoot(
    "rust-entry-path-enforced",
    {
      "packages/org/example/good-plus/package.json": JSON.stringify({
        name: "@-/org.example.good-plus",
        type: "module",
      }),
      "packages/org/example/good-plus/README.md": "# @-/org.example.good-plus\n",
      "packages/org/example/good-plus/Cargo.toml": `[package]
name = "org-example-good-plus"
version = "0.1.0"

[lib]
path = "+.rs"
`,
      "packages/org/example/good-plus/+.rs": "pub fn ok() {}\n",

      "packages/org/example/legacy-src/package.json": JSON.stringify({
        name: "@-/org.example.legacy-src",
        type: "module",
      }),
      "packages/org/example/legacy-src/README.md": "# @-/org.example.legacy-src\n",
      "packages/org/example/legacy-src/Cargo.toml": `[package]
name = "org-example-legacy-src"
version = "0.1.0"
`,
      "packages/org/example/legacy-src/src/lib.rs": "pub fn legacy() {}\n",

      "packages/org/example/bin-root/package.json": JSON.stringify({
        name: "@-/org.example.bin-root",
        type: "module",
      }),
      "packages/org/example/bin-root/README.md": "# @-/org.example.bin-root\n",
      "packages/org/example/bin-root/Cargo.toml": `[package]
name = "org-example-bin-root"
version = "0.1.0"

[[bin]]
name = "tool"
path = "_tool.rs"
`,
      "packages/org/example/bin-root/_tool.rs": "fn main() {}\n",

      "packages/org/example/bin-src/package.json": JSON.stringify({
        name: "@-/org.example.bin-src",
        type: "module",
      }),
      "packages/org/example/bin-src/README.md": "# @-/org.example.bin-src\n",
      "packages/org/example/bin-src/Cargo.toml": `[package]
name = "org-example-bin-src"
version = "0.1.0"

[[bin]]
name = "tool"
path = "src/main.rs"
`,
      "packages/org/example/bin-src/src/main.rs": "fn main() {}\n",

      "Cargo.toml": `[workspace]
members = [
  "packages/org/example/good-plus",
  "packages/org/example/legacy-src",
  "packages/org/example/bin-root",
  "packages/org/example/bin-src"
]

[workspace.dependencies.org-example-good-plus]
path = "packages/org/example/good-plus"

[workspace.dependencies.org-example-legacy-src]
path = "packages/org/example/legacy-src"

[workspace.dependencies.org-example-bin-root]
path = "packages/org/example/bin-root"

[workspace.dependencies.org-example-bin-src]
path = "packages/org/example/bin-src"
`,
    },
    { rustEntryPath: "+.rs" },
  );

  const messages = await repo.messages("package-manifest");
  const text = texts(messages).join("\n");
  assert.ok(!text.includes("good-plus"), text);
  assert.ok(!text.includes("bin-root"), text);
  assert.match(text, /legacy-src\/Cargo\.toml: \[lib\] path must be "\+\.rs"/);
  assert.match(text, /bin-src\/Cargo\.toml: \[\[bin\]\] path must be at the package root/);
  assert.match(text, /remove src\/; Rust sources live at the package root/);

  // Reversing rustEntryPath to "src/lib.rs" accepts legacy-src and bin-src, rejects good-plus and bin-root.
  const srcOnly = texts(
    await lint("package-manifest", "", repo.config, {
      rootDir: repo.dir,
      rustEntryPath: "src/lib.rs",
    }),
  ).join("\n");
  assert.ok(!srcOnly.includes("legacy-src"), srcOnly);
  assert.ok(!srcOnly.includes("bin-src"), srcOnly);
  assert.match(srcOnly, /good-plus\/Cargo\.toml: \[lib\] path must be "src\/lib\.rs"/);
  assert.match(srcOnly, /bin-root\/Cargo\.toml: \[\[bin\]\] path must be under "src\/"/);
});

const launcher = fileURLToPath(new URL("../npm/flatcap/bin/flatcap.js", import.meta.url));
function launch(env, ...args) {
  return spawnSync(process.execPath, [launcher, ...args], {
    encoding: "utf8",
    env: { ...process.env, ...env },
  });
}
test("the npm launcher passes on arguments, output and the exit status", () => {
  const env = { FLATCAP_BINARY: binary };
  const version = launch(env, "--version");
  assert.match(version.stdout, /^flatcap \d+\.\d+\.\d+\n$/);
  assert.equal(version.stderr, "");
  assert.equal(version.status, 0);

  const file = write(app.file("launched.ts"), 'import "./local";');
  try {
    const found = launch(env, "check", "--cwd", root, "--format", "json", file);
    assert.ok(JSON.parse(found.stdout).some((m) => m.ruleId === "flatcap/no-relative-imports"));
    assert.equal(found.status, 1);
  } finally {
    fs.rmSync(file);
  }
  assert.equal(launch(env, "check", "--rule", "no-such-rule").status, 2);
});
test("the npm launcher explains a binary that cannot run", () => {
  for (const [name, mode] of [["missing"], ["not-executable", 0o644]]) {
    const file = path.join(root, name);
    if (mode !== undefined) fs.writeFileSync(file, "", { mode });
    const run = launch({ FLATCAP_BINARY: file }, "check");
    assert.match(run.stderr, /^flatcap: .+/);
    assert.equal(run.status, 2);
  }
});
