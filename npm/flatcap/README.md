# flatcap

Checks a [Flatcap](https://github.com/leonsilicon/flatcap) monorepo: package layout, names, manifests, imports,
entrypoints and Rust packages, in one native, parallel pass. A Rust binary built on the [oxc](https://oxc.rs)
parser: a monorepo of 3,400 source files and 875 Rust crates takes about a second of processor time, spread over every core.

```sh
npm install --save-dev flatcap

npx flatcap check                      # check the working directory
npx flatcap check packages apps        # check some paths
npx flatcap check --format json        # machine-readable findings
npx flatcap check --fix                # settle what can be settled without a decision
```

Exit status is `1` when there are findings, `0` when there are none, and `2` for a usage or installation error.
Run it from a task, a Git hook or CI; in a Vite+ workspace, add it to the task that runs `vp check`.

## Configuration

`flatcap check` reads the `flatcap` field of the `package.json` in its working directory:

```json
{
  "flatcap": {
    "ignorePatterns": ["dist/**", "www/**"],
    "packagesDir": "packages",
    "scope": "@-"
  }
}
```

| Key                      | Default                       | Meaning                                                                                  |
| ------------------------ | ----------------------------- | ---------------------------------------------------------------------------------------- |
| `ignorePatterns`         | `[]`                          | Gitignore-style patterns of files to skip. `.gitignore` is always honoured.               |
| `rootDir`                | discovered from each file     | The workspace root.                                                                      |
| `packagesDir`            | `"packages"`                  | Where packages live, relative to `rootDir`.                                              |
| `scope`                  | `"@-"`                        | The npm scope of package names.                                                          |
| `wrappersDir`            | `"com/npmjs"`                 | npm wrapper packages, relative to `packagesDir`.                                         |
| `allowSourceDirectory`   | `false`                       | Allow a `src/` folder of TypeScript in packages without a `Cargo.toml` (framework layouts). |
| `cratesDir`              | none                          | Generate every package's `Cargo.toml` into this directory, e.g. `"crates"` ([Generated crates](#generated-crates)). |
| `separateCrates`         | `[]`                          | Package paths, each with everything below it, that stay crates of their own, while migrating to `cratesDir`. |
| `crateOwnerPrefix`       | none                          | A path prefix left out of Cargo `[package]` names, e.g. `"org/example"`.                 |
| `crateNameSeparator`     | `"-"`                         | `"-"` or `"_"` between path segments in Cargo crate names.                               |
| `rustEntryPath`          | none                          | Enforce a specific Cargo `[lib]` entry path (e.g. `"+.rs"` or `"src/lib.rs"`), and matching `[[bin]]` directory for bin-only crates. |
| `allowRustSrcSubfolders` | `[]`                          | Package paths whose Rust source directory may still have subfolders, while migrating.    |
| `componentRoots`         | `[packagesDir]`               | Trees where `components/` folders group packages, e.g. `["apps", "packages", "www"]`.    |
| `componentFolders`       | `["components", "_components"]` | Names of those grouping folders.                                                       |
| `allowUnpackagedPaths`   | `[]`                          | Paths, relative to `rootDir`, that may hold files outside any package, while migrating.  |
| `publicPackages`         | `[]`                          | Package paths, each with everything below it, that are public on purpose even when only their parent uses them. |
| `allowDependencyCycles`  | `[]`                          | Package paths, each with everything below it, left out of `no-dependency-cycles`, while migrating. |

`--settings '<json>'` or `--settings @file.json` replaces the field for one run.

## Options

| Option                       | Meaning                                                                                      |
| ---------------------------- | -------------------------------------------------------------------------------------------- |
| `--settings <json \| @file>` | The configuration, in place of the `flatcap` field of the root `package.json`.               |
| `--ignore-pattern <glob>`    | Gitignore-style pattern of files to skip, added to `ignorePatterns`. Repeatable.              |
| `--cwd <dir>`                | Directory whose `package.json` configures the check, and that relative paths resolve against. |
| `--format text \| json`      | Output format. JSON findings carry `file`, `ruleId`, `messageId`, `message`, 1-based `line`/`column` (UTF-16 columns), `endLine`, `endColumn`, and byte offsets `start`/`end`. |
| `--rule <name>`              | Report only this rule, with or without `flatcap/`. Repeatable. `rust-resolve` selects the four Rust name-resolution rules, and then no JavaScript or TypeScript is read. |
| `--target <triple \| host>`   | For the Rust name-resolution rules, leave out code that only other platforms compile.        |
| `--no-tests`                 | For the Rust name-resolution rules, leave out test, bench and example targets and `#[cfg(test)]` code. |
| `--fix`                      | Make every edit that settles a finding without changing what the code does, then report what is left ([Fixing Rust code](#fixing-rust-code)). |
| `--list-files`               | Print the files that would be checked and exit.                                              |

Files are found with `.gitignore` honoured, from the workspace root down; `node_modules` and `.git` are skipped, and
packages in gitignored directories are not looked for. Each directory given (the working directory by default) is also
checked as a whole: the manifests of every package in it, including packages with no code. Checking the workspace root,
or a file directly in it, adds what concerns the whole workspace: files outside any package, duplicate package names and
the root `Cargo.toml`. File names are case-sensitive on every platform, so that what passes on macOS passes on Linux.
A file that cannot be read or parsed is named on standard error and skipped. A finding about a manifest, a `Cargo.toml` or a stray file is reported once, at that file.
Findings in code are suppressed with `// oxlint-disable…` or `// eslint-disable…` comments (block,
`-line`, `-next-line`), as in Oxlint: `// oxlint-disable-next-line flatcap/no-relative-imports -- reason`.

## Rules

| Rule                                         | Checks                                                                                  |
| -------------------------------------------- | --------------------------------------------------------------------------------------- |
| `flatcap/package-name`                       | Package names are reverse-DNS names in the scope.                                       |
| `flatcap/package-name-matches-path`          | A package's name is its path under `packagesDir`.                                       |
| `flatcap/package-manifest`                   | Every package manifest: `type: module`, `imports`, a public root export, a README headed with the exact name, `workspace:` versions, existing targets, Rust layout. |
| `flatcap/flat-package-files`                 | Code stays beside its manifest.                                                         |
| `flatcap/no-unpackaged-files`                | Every file under `packagesDir` belongs to a package.                                    |
| `flatcap/component-packages`                 | `components/` folders group packages and are not packages themselves.                   |
| `flatcap/no-relative-imports`                | No relative imports outside `__tests__/`.                                               |
| `flatcap/no-encapsulation-violating-imports` | `_` packages are imported only from inside their parent.                                |
| `flatcap/no-needlessly-public-packages`      | A package that only its parent's tree uses is marked `_`.                               |
| `flatcap/no-dependency-cycles`               | Packages do not depend on each other in a cycle.                                        |
| `flatcap/no-workspace-import-bypass`         | Imports go through a package's public exports, never past its boundary.             |
| `flatcap/no-undeclared-dependencies`         | Every imported package is a declared dependency.                                        |
| `flatcap/no-unresolved-imports`              | `#` imports and package subpaths resolve.                                               |
| `flatcap/no-export-from-private-file`        | Underscore script files export nothing.                                                 |
| `flatcap/public-entrypoints`                 | `+` entrypoints only re-export `#imports`.                                              |
| `flatcap/no-cross-package-reexports`         | A package never re-exports another package; only npm wrappers do.                       |
| `flatcap/private-script-files`               | `_name` and `__name` scripts have a shebang and the executable bit.                     |
| `flatcap/generated-files`                    | Dash-prefixed files say they are generated, and generated files are dash-prefixed.      |
| `flatcap/rust-packages`                      | With `cratesDir`: every `cargo` field is valid and the generated files match it.        |
| `flatcap/movable-rust-packages`              | With `cratesDir`: a Rust package's code does not depend on which crate it is in.          |

### Conventions

By default `packages/org/example/button` must declare `@-/org.example.button`. A leading `+` on a directory marks a
detached package and is omitted from its name. Packages use `type: module`, an `imports` object, a public root export,
and a README headed with the exact package name. Dependencies on other Flatcap packages use `workspace:` versions.

Code stays beside its manifest. Nested packages, `__tests__/`, `@assets/`, `generated/`, dot folders, and a `+/`
public export tree are supported. Tests may use relative imports within their owning package; they still respect
dependency declarations and package boundaries. Asset, generated, and dot folders skip file and import conventions.

`_` package segments protect a subtree to its parent scope, and every `_` segment on the way to a package applies. A
detached package, including its descendants, cannot consume protected packages. Self-imports are allowed. A leading `__`
marks a script file with no `bin` entry and never a folder: `package-name` reports a package in a `__` folder, which
stays protected like `_` until it is renamed. Names such as `__tests__` and `__mocks__` are exempt.

`no-needlessly-public-packages` reports a public package nested directly in another package when everything that depends
on it, or on a package inside it, is inside that parent. Dependents are read from every tracked `package.json` and
`Cargo.toml`, and from imports in files the root package owns, such as `vite.config.ts`; the root's own dependency list
is not a use, since it often only installs packages. Uses flatcap cannot read, such as a Gradle project, do not count:
list those packages in `publicPackages`. A package with no dependents is not reported.

`no-dependency-cycles` reports each group of packages that reach each other through `dependencies`, `peerDependencies`
or `optionalDependencies` once, with its shortest cycle. `devDependencies` are left out, and Cargo already rejects cycles
between crates. With `cratesDir`, `cargo` dependencies are checked too, apart from the npm ones. Both rules check the
whole workspace, so they run when the workspace root is checked.

Import checks cover static imports, re-exports, dynamic string imports (including constant templates), `require`,
`require.resolve`, TypeScript import types, and import-equals. They follow `#` aliases, check declared dependencies,
prevent filesystem and symlink escapes, and enforce public workspace exports. Imports and exports maps support exact
entries, wildcard patterns, nested conditions, fallback arrays, null exclusions, and query suffixes. External npm
modules are checked for declaration, not installed-module resolution. Computed module names cannot be checked.

Public code exports use `+.ts` (or `+server.ts`) for the root, `+foo.ts` for `/foo`, `+foo__bar.ts` or `+/foo/bar.ts`
for `/foo/bar`, with equivalent JS/TS extensions. These files contain only explicit re-exports through `#imports`.
npm wrappers under `packages/com/npmjs` may re-export their upstream package with `export *`. No other package
re-exports another package: `no-cross-package-reexports` reports `export … from` a package (directly or through a `#`
alias that names one) and `export { x }`, `export default x`, `export const y = x.z` or `export type Y = X` where `x`
or `X` is imported from another package. Import each name from the package that defines it instead. A package's own
`_` descendants count as part of it: nothing outside it may import them, so it may re-export them.

An underscore script needs a shebang and executable permission (not checked on Windows); `_build.ts` also needs a
matching `bin._build` entry, and `__build.ts` must not have one (`package-manifest` checks both). A dash prefix marks
a generated source file (`-types.ts`): `generated-files` requires every dash-prefixed file to open with a comment that
says it is generated (`// Generated by <tool>. Do not edit.`, `// @generated`), and every file that opens with such a
comment to be dash-prefixed.

### Rust packages

A Flatcap package may pair `package.json` with `Cargo.toml`. By default, Rust sources live in a **flat** `src/`
directory (`lib.rs`, `grab.rs`, …). Alternative layouts declared via `[lib].path` (e.g. `[lib] path = "+.rs"` at the
package root or `[lib] path = "rust/entry.rs"` in a custom flat directory) and `[[bin]].path` for bin-only crates are
always supported; when sources live at the package root, sibling `.rs` files must remain flat (no nested `.rs`
subfolders unless listed in `allowRustSrcSubfolders`, and no stray `src/`). `build.rs` sits beside `Cargo.toml`.
Integration tests and benches live in `__tests__/` and are declared with `[[test]]` / `[[bench]]` and `path`. Packages
do not use `tests/`, `benches/`, `examples/` or `crates/` directories. `package-manifest` checks:

- **Home:** `[package]` `Cargo.toml` files under `packagesDir` sit beside `package.json`.
- **Name:** `[package].name` is the package path under `packagesDir`, minus `crateOwnerPrefix`, with path segments
  joined by `crateNameSeparator`. Library-name collisions after normalising `-` and `_` are errors, and custom
  `[lib] name` overrides are rejected.
- **Layout & entry path:** conventional `src/` (only in packages with `Cargo.toml`), custom `[lib].path` / `[[bin]].path`
  subdirectories, or package-root `.rs` files must be flat unless the package path is in `allowRustSrcSubfolders`.
  When `rustEntryPath` is set (e.g. `"+.rs"` or `"src/lib.rs"`), every library crate must use that `[lib].path` and
  bin-only crates must place their `[[bin]]` targets in its parent directory.
- **Workspace:** the root `Cargo.toml` lists every Rust package in `[workspace].members`, and each has a
  `[workspace.dependencies]` entry whose `path` lies under `packagesDir` with the expected crate name. Root entries
  without a `path`, or outside `packagesDir`, form the shared version catalog. Member manifests use
  `name.workspace = true` when the root table defines that key. Path dependencies in member manifests are forbidden.
- **Standalone workspaces:** a package whose own `Cargo.toml` defines `[workspace]` and whose directory is in the root
  `[workspace].exclude` is exempt from the root members and dependencies requirements, and resolves `workspace = true`
  against its own table. A package with `[workspace]` that is not excluded, or an excluded package without one, is an
  error that says how to fix it.
- **Privacy:** `_` and detached-package restrictions apply to `workspace = true` dependencies on Flatcap
  crates, through `package =` renames.
- **Manifest:** Rust packages may omit TypeScript `imports` and a root `exports` entry.

### Generated crates

With `cratesDir` set, a Rust package has no `Cargo.toml`. Its `package.json` has a `cargo` field, and
`flatcap generate` writes the manifests:

```json
{
  "name": "@-/org.example.frame.tick",
  "type": "module",
  "cargo": {
    "dependencies": {
      "@-/org.example.frame.clock": "workspace:*",
      "serde": "catalog:",
      "rayon": { "workspace": true, "features": ["web_spin_lock"] }
    }
  }
}
```

The field takes Cargo's own keys: `package`, `lib`, `bin`, `test`, `bench`, `example`, `features`, `dependencies`,
`dev-dependencies`, `build-dependencies`, `target` and `lints`. A package of the workspace is listed by its package name,
with `"workspace:*"` or an object of Cargo's keys. Any other crate is listed as `"catalog:"` (its version is in the root
`[workspace.dependencies]`), a version, or an object. Paths are relative to the package.

flatcap fills in the rest: the crate's name, the library path (`+.rs`, or `rustEntryPath`), `build.rs`, the
`description`, and every `[workspace.package]` key and `[workspace.lints]` of the root. Set a `cargo.package` key, or
`cargo.lints`, to override what the workspace gives, or to `null` to leave it out.

**Crates.** Nobody declares a crate boundary. Two packages share a crate when they are inside the same outermost Rust
package and in the same layer. A package's layer is one higher than that of a package it depends on when that one is
in another outermost package, or has to be a crate alone, and otherwise the same. So a dependency between two crates
always goes to a lower layer, and crates cannot depend on each other in a cycle. Packages that do are reported.

Packages that share a crate share its dependencies. Their features are joined, but the version has to be written the
same way in each, so prefer `"catalog:"`.

A package is a crate alone only where Rust or Cargo leaves no choice. The reason is at the top of its `Cargo.toml`:

- it has a `build.rs`, an exported macro, optional or build dependencies, or any `cargo` key
  other than `dependencies`, `dev-dependencies` and `target`;
- another package lists it as an optional dependency;
- a build script or procedural macro uses it, also through other packages: Cargo compiles it once more for those;
- its `+.rs` starts with a `#![cfg(…)]` that asks for `test` or a feature, which are settings of one crate;
- its `+.rs` has an attribute that Rust accepts only at the root of a crate, such as `#![recursion_limit]` or `#![no_std]`;
- its tests use a package that depends on it, or list the package itself to turn on its features.

A crate with one package has that package's name. One with several is named after the outermost package and counted
from the bottom, such as `org-example-frame-layer1`, and has a generated `lib.rs` with a module for each. Code that can
only name a crate, such as a binary, an integration test or a crate outside `packagesDir`, uses the package's own
crate name: flatcap then adds a small crate of that name that re-exports the module.

**Wiring.** Rust files name another package as `super::<its crate name>`, wherever it is. flatcap writes the `use` lines
behind that name to `-packages.rs`, and the entry file takes them in:

```rust
include!("-packages.rs");

mod step;
pub use step::step;
```

The entry file can re-export a package as a whole, as in `pub use org_example_clock as clock;`: that line of
`-packages.rs` is then a `pub use`.

So no Rust code changes when a package moves to another crate. A package keeps its private names from the others in its
crate, because each is a module and rustc checks it. A package that is only for some platforms starts its `+.rs` with
`#![cfg(…)]`. On the others it is there but empty, as a crate would be.

**Setup.** The root `Cargo.toml` stays as it is, with `members = ["crates/*"]` for the packages. Crates outside
`packagesDir` depend on a package with `path = "…/crates/<crate>"`. Run `flatcap generate` after installing and before
Cargo; it writes only what changed. The crate name of a `_` package has a double underscore, so set
`non_snake_case = "allow"` in `[workspace.lints.rust]`. The generated files hold nothing of their own, so Git can
ignore them:

```gitignore
/crates/
-packages.rs
```

| Option                       | Meaning                                                                                      |
| ---------------------------- | -------------------------------------------------------------------------------------------- |
| `--check`                    | Write nothing. List the generated files that are missing or out of date, and exit with 1 if there are any. |
| `--settings`, `--cwd`        | As for `flatcap check`.                                                                      |

**Folders.** A `build.rs` runs in the folder of its package, as before, and `CARGO_MANIFEST_DIR` in its environment is
that folder: flatcap writes a small build script to `crates/<crate>` that starts it there, so it needs a `pub fn main`.
Tests run in the folder of the manifest, which is `crates/<crate>` and not the package, and that is also what
`env!("CARGO_MANIFEST_DIR")` says. Every crate is as far from the root, so a path to the package from there is right
whichever crate it is in: `concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/org/example/clock")`.

`rust-packages` reports a `cargo` field that cannot be generated from, packages that depend on each other, and stale
files. A package with its own `Cargo.toml` is reported unless that is a standalone workspace. `movable-rust-packages`
reports what rustc accepts only because of the crate a package is in now: `crate::`, `pub(crate)`, a `super::` that
leaves the package, a crate or package it does not list, an `impl` for another package's type, `CARGO_*` variables, and
a `pub use` of a whole package outside the entry file. It reports `env!("CARGO_MANIFEST_DIR")` without such a path in every Rust
file of a package, `build.rs` and tests included, and a path that leads nowhere because a package moved.

#### Fixing Rust code

`flatcap check --fix` makes the edits of these two rules that need no decision:

| Written                                   | Becomes, two modules below the package          |
| ----------------------------------------- | ----------------------------------------------- |
| `crate::state::Account`                   | `super::super::state::Account`                  |
| `org_example_clock::now()`                | `super::super::org_example_clock::now()`        |
| `pub(crate) fn`                           | `pub(in super::super) fn`, or no `pub` in the entry file |
| `#[serde(with = "crate::codec")]`         | `#[serde(with = "super::super::codec")]`       |
| no `include!("-packages.rs");`            | that line, above the first item of the entry file |
| `use org_example_clock::{self, now};` in the entry file | `use org_example_clock::{now};`, because `-packages.rs` brings in the package |
| `env!("CARGO_MANIFEST_DIR")`               | `concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/org/example/clock")` |
| `fn main` in `build.rs`                   | `pub fn main`                                   |

Each name keeps its meaning and each item stays visible to the same code. How far up a package is follows from the `mod`
items that lead to a file, `#[path]` included. A finding is only reported, and its code left alone, where that is not
certain: in a `macro_rules!` definition, in a generated file, and in a file that nothing includes, that is a module at two
depths, or that a test, binary or other package compiles too. Run `cargo fmt` afterwards, which sorts the changed `use`
lines, and `flatcap generate`.

### Rust name resolution

Errors that otherwise cost a full Cargo build each, found with about half a second of processor time on an 875-crate
workspace, spread over every core. Each target of each workspace member is read from its root through its `mod`
declarations. A quick look at the tokens clears the targets that certainly have nothing to report; the others are parsed
in full with `syn`, which alone decides.

| Rule                                      | Finds                                                                                         |
| ----------------------------------------- | --------------------------------------------------------------------------------------------- |
| `flatcap/no-undeclared-rust-crates`       | A path, import, attribute or macro that names a crate the target may not use: not declared at all, only a dev-dependency outside tests, or not a build dependency in `build.rs`. |
| `flatcap/no-unresolved-rust-paths`        | `crate::foo` where the crate root declares nothing named `foo`.                               |
| `flatcap/no-missing-rust-modules`         | `mod foo;` with no `foo.rs`, `foo/mod.rs` or `#[path]` file.                                   |
| `flatcap/no-unresolved-rust-dependencies` | `workspace = true` with no `[workspace.dependencies]` entry, a `path` with no package of that name, a workspace member that does not exist. |

They report only what is certainly an error. A glob import from a crate outside the workspace, a macro that could
declare the name, a file that does not parse and a gitignored (generated) file all make them stay silent, so they
are safe to run in front of a build:

```sh
flatcap check --rule rust-resolve --no-tests --target host && cargo build
```

## Editors

Findings are not shown in editors yet; a language server is planned. `eslint-plugin-flatcap`, which ran the same
rules inside ESLint and Oxlint, is deprecated in favour of this package.

## Platforms

`flatcap` is a small launcher with the binaries in optional dependencies, one per platform: `flatcap-darwin-arm64`
and `flatcap-linux-x64-gnu`. There is no postinstall script. Set `FLATCAP_BINARY` to run a different binary.

The rule design originates in ImproveLabs/Haniverse; see NOTICE.
