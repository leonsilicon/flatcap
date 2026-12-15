# eslint-plugin-flatcap

Enforce [Flatcap](https://github.com/leonsilicon/flatcap) package architecture with ESLint 9/10, Oxlint, or Vite+. No runtime dependencies and no repository-specific checker script.

```sh
npm install --save-dev eslint-plugin-flatcap
```

Requires Node.js 20.19 or newer. ESLint is an optional peer dependency; Oxlint and Vite+ users do not need to install it.

## ESLint flat config

```js
// eslint.config.js
import flatcap from "eslint-plugin-flatcap";

export default [flatcap.configs.recommended];
```

Use your normal TypeScript parser configuration for `.ts`/`.tsx` files. The plugin does not install or select a parser. Run `eslint .` so the root config participates in workspace validation.

## Vite+

```ts
// vite.config.ts
import { defineConfig } from "vite-plus";
import flatcap from "eslint-plugin-flatcap";

export default defineConfig({
  lint: {
    ...flatcap.configs.oxlint,
    options: { typeAware: true, typeCheck: true },
  },
});
```

Run `vp check` as usual. All rules execute in Oxlint's JavaScript plugin host. You do not need ESLint, an additional CLI, or a check-flatcap workspace package.

## Oxlint

```json
{
  "jsPlugins": ["eslint-plugin-flatcap"],
  "rules": {
    "flatcap/flat-package-files": "error",
    "flatcap/package-name": "error",
    "flatcap/package-name-matches-path": "error",
    "flatcap/package-manifest": "error",
    "flatcap/no-unpackaged-files": "error",
    "flatcap/component-packages": "error",
    "flatcap/no-relative-imports": "error",
    "flatcap/no-encapsulation-violating-imports": "error",
    "flatcap/no-workspace-import-bypass": "error",
    "flatcap/no-undeclared-dependencies": "error",
    "flatcap/no-unresolved-imports": "error",
    "flatcap/no-export-from-private-file": "error",
    "flatcap/private-script-files": "error",
    "flatcap/public-entrypoints": "error"
  }
}
```

JavaScript/TypeScript Oxlint configs can spread `flatcap.configs.oxlint` instead.

## Conventions

By default `packages/org/example/button` must declare `@-/org.example.button`. A leading `+` on a directory marks a detached package and is omitted from its name. Packages use `type: module`, an `imports` object, a public root export, and a README headed with the exact package name. Dependencies on other Flatcap packages use `workspace:` versions.

Code stays beside its manifest. Nested packages, `__tests__/`, `@assets/`, `generated/`, dot folders, and a `+/` public export tree are supported. Tests may use relative imports within their owning package; they still respect dependency declarations and package boundaries. Asset, generated, and dot folders skip file/import conventions.

`_` package segments protect a subtree to its parent scope. `__` segments restrict consumption to the parent package. Descendant implementation packages can own their own nested helpers; sibling packages cannot bypass an outer private boundary using a deeper `_` segment. A detached package, including its descendants, cannot consume protected or private packages. Self-imports are allowed.

Import checks cover static imports, re-exports, dynamic string imports (including constant templates), `require`, `require.resolve`, TypeScript import types, and import-equals. They follow `#` aliases, check declared dependencies, prevent filesystem and symlink escapes, and enforce public workspace exports. Imports/exports maps support exact entries, wildcard patterns, nested conditions, fallback arrays, null exclusions, and query suffixes. External npm modules are checked for declaration, not installed-module resolution. Computed module names cannot be statically checked.

Public code exports use `+.ts` (or `+server.ts`) for the root, `+foo.ts` for `/foo`, `+foo__bar.ts` or `+/foo/bar.ts` for `/foo/bar`, with equivalent JS/TS extensions. These files contain only explicit re-exports through `#imports`. npm wrappers under `packages/com/npmjs` may re-export their upstream package with `export *`. An underscore script needs a shebang and executable permission (permission check is skipped on Windows); `_build.ts` also needs a matching `bin._build` entry. Dash-prefixed helpers can export internally but cannot be exposed by public entrypoints.

## Settings

All rules share `settings.flatcap`:

```js
settings: {
  flatcap: {
    rootDir: ".", // optional; normally discovered from the file's workspace ancestors
    packagesDir: "packages", // relative to rootDir
    scope: "@-",
    wrappersDir: "com/npmjs", // relative to packagesDir
    allowSourceDirectory: false, // opt in to framework src/ layouts
    crateOwnerPrefix: "org/example", // omit from Cargo [package] names; default: none
    crateNameSeparator: "-", // "-" or "_" between path segments in Cargo crate names; default: "-"
    allowRustSrcSubfolders: ["legacy/crate"], // migration allowlist; remove entries once src/ is flat
    componentRoots: ["apps", "packages", "www"], // relative to rootDir; default: [packagesDir]
    componentFolders: ["components", "_components"], // default
    allowUnpackagedPaths: ["packages/legacy"], // relative to rootDir; migration allowlist
  },
}
```

The `allowSourceDirectory` option preserves Haniverse's `src/` exception for flat TypeScript in packages **without** a `Cargo.toml`. Packages that ship Rust use a flat `src/` tree for `.rs` sources only; the same directory name must not hold TypeScript unless `allowSourceDirectory` is enabled on a package with no `Cargo.toml`. Package APIs and encapsulation remain checked. Framework adapters outside `packages/` are exempt from layout rules, but imports of Flatcap packages still respect encapsulation, declared dependencies, and public exports.

## Repository layout rules

Two repository-level rules complement the per-file checks. Both walk **tracked** files (`git ls-files --cached` when `rootDir` is a Git repository root; otherwise a filesystem walk that skips `node_modules`, `dist`, `build`, `coverage`, and dot entries), so lint a root-level source/config file (such as `eslint.config.js` or `vite.config.ts`) to run the walk.

- **`no-unpackaged-files`:** every tracked file under `packagesDir` belongs to a package: some ancestor directory below `packagesDir` has a `package.json`. A file directly in `packagesDir`, or in a folder with no manifest above it, is reported (`flat-package-files` covers the same mistake for source files in editor lint). List prefixes in `allowUnpackagedPaths` (relative to `rootDir`) while migrating.
- **`component-packages`:** a `components/` or `_components/` folder under a component root (`componentRoots`, default `packagesDir`; set `["apps", "packages", "www"]` for apps and websites) groups subpackages. It may not have its own `package.json`, and each `.ts`/`.tsx` file in it must belong to a package that is a descendant of the folder (a file directly in `components/`, or in a subfolder with no `package.json` between the file and the folder, is reported). `@*` asset folders and `__tests__/` are skipped. The per-file half runs on every linted `.ts`/`.tsx` file; the manifest half runs from the root-level lint. Use `componentFolders` to rename the grouping folders.

## Rust packages

A Flatcap package may pair `package.json` with `Cargo.toml`. Rust sources live in a **flat** `src/` directory (`lib.rs`, `grab.rs`, …). `build.rs` sits beside `Cargo.toml`. Integration tests and benches live in `__tests__/` and must be declared with `[[test]]` / `[[bench]]` and `path`. Packages must not use `tests/`, `benches/`, `examples/`, or `crates/` directories.

`package-manifest` enforces Rust layout during the manifest walk (including packages with no TypeScript):

- **Home:** `[package]` `Cargo.toml` files under `packagesDir` must sit beside `package.json`.
- **Name:** `[package].name` matches the package path under `packagesDir`, minus `crateOwnerPrefix`, with path segments joined by `crateNameSeparator` (`"-"` by default, or `"_"` while preserving `-` inside each segment). Library-name collisions after normalising `-` and `_` are errors. Custom `[lib] name` overrides are rejected.
- **`src/`:** Only in packages with `Cargo.toml`; flat unless the package path is listed in `allowRustSrcSubfolders` during migration (remove the entry once `src/` is flat).
- **Workspace:** The repository root `Cargo.toml` lists every Rust package in `[workspace].members`. Each Flatcap Rust package also has a `[workspace.dependencies]` entry whose `path` lies under `packagesDir` with the expected crate name (`package =` may rename the key only when it still matches). Root entries without a `path`, or whose `path` lies outside `packagesDir` (generated crates, app crates), form the shared version catalog and are not required to map to Flatcap packages; third-party versions may live in the root table but members are not required to list them. Member manifests use `name.workspace = true` when the root table defines that key; `{ version = ... }` and version strings remain valid for third-party crates. Path dependencies in member manifests are forbidden.
- **Standalone workspaces:** A Rust package whose own `Cargo.toml` defines `[workspace]` **and** whose directory is listed in the root `[workspace].exclude` is a standalone workspace (for example a Dylint lint library with its own nightly toolchain and `.cargo/config.toml`; Cargo forbids listing a manifest with `[workspace]` in another workspace's `members`). It is exempt from the root `[workspace].members` and `[workspace.dependencies]` requirements; no setting is needed. Its `workspace = true` dependencies resolve against its own `[workspace.dependencies]`, and every other package rule (name, flat `src/`, `__tests__/`, `package.json`, README) still applies. A package with `[workspace]` that is not excluded, or an excluded package without `[workspace]`, is an error that says how to fix it.
- **Privacy:** `_` / `__` segment rules and detached-package restrictions apply to `workspace = true` dependencies only when the root entry is a Flatcap workspace crate (a `path` under `packagesDir`), resolving through `package =` renames rather than the dependency key alone.
- **Manifest:** Rust packages may omit TypeScript `imports` and a root `exports` entry; README title and npm package name rules still apply.

Mixed packages may keep optional `+.ts` and `imports` when they also ship a crate.

## Workspace checks and caching

`package-manifest` validates the owning package on every source lint. When a root-level source/config file is linted, it also walks package manifests, including packages with no source files. Include your root `eslint.config.js`/`vite.config.ts` in full checks. A partial lint of one package intentionally cannot validate an unrelated package with no source. Do not enable ESLint's persistent `--cache` for authoritative architecture checks: it does not track changes in dependency manifests or READMEs. Editor checks and repeated uncached runs re-read metadata; the plugin keeps no global "already reported" state.

## Rules

Every rule above is enabled at `error` in `configs.recommended` and `configs.oxlint`. Individual rules can be disabled using standard linter overrides. `flatcapRecommendedRules` exports the severity map; `flatcapPlugin`, `flatcapOxlintPlugin`, and the default export refer to the same plugin.

The rule design originates in ImproveLabs/Haniverse; see NOTICE. This package generalizes those rules for other repositories and adds manifest, public API, dependency, and boundary validation.
