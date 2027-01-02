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
npx flatcap generate                   # write the one crate of all Rust packages
npx flatcap cargo test app.window      # run Cargo on some of them only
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
| `ignorePatterns`         | `[]`                          | Gitignore-style patterns of files to skip, package manifests included. `.gitignore` is always honoured. |
| `rootDir`                | discovered from each file     | The workspace root.                                                                      |
| `packagesDir`            | `"packages"`                  | Where packages live, relative to `rootDir`.                                              |
| `scope`                  | `"@-"`                        | The npm scope of package names.                                                          |
| `wrappersDir`            | `"com/npmjs"`                 | npm wrapper packages, relative to `packagesDir`.                                         |
| `allowSourceDirectory`   | `false`                       | Allow a `src/` folder of TypeScript in packages without a `Cargo.toml` (framework layouts). |
| `crate`                  | none                          | Make all Rust packages modules of one generated crate, e.g. `{ "name": "demo" }` ([One crate](#one-crate)). |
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
| `--target <triple \| host>`   | For the Rust name-resolution rules, leave out code that only other platforms compile. Knows Android, Linux, macOS, iOS, Windows and WebAssembly, such as `wasm32-unknown-unknown`. |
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
| `flatcap/no-undeclared-dependencies`         | Every imported package is a declared dependency. Node's modules and Bun's (`bun:ffi`, `bun:jsc`, `bun:sqlite`, `bun:test`) need none. |
| `flatcap/no-unresolved-imports`              | `#` imports and package subpaths resolve.                                               |
| `flatcap/no-export-from-private-file`        | Underscore script files export nothing.                                                 |
| `flatcap/public-entrypoints`                 | `+` entrypoints only re-export `#imports`.                                              |
| `flatcap/no-cross-package-reexports`         | A package never re-exports another package; only npm wrappers do.                       |
| `flatcap/private-script-files`               | `_name` and `__name` scripts have a shebang and the executable bit.                     |
| `flatcap/generated-files`                    | Dash-prefixed files say they are generated, and generated files are dash-prefixed.      |
| `flatcap/rust-packages`                      | With `crate`: every `cargo` field is valid, the generated files match it, and apps list the packages they use. |
| `flatcap/movable-rust-packages`              | With `crate`: Rust code names only its own package and the packages it lists.             |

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
between crates. With `crate`, `cargo` dependencies are checked too, apart from the npm ones, and so are their
`dev-dependencies`: unit tests are in the crate of their package, so packages whose tests use each other cannot be crates
of their own. Move such a test to the package that uses the others. Both rules check the whole workspace, so they run when
the workspace root is checked.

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
Integration tests and benches live in `__tests__/` and are declared with `[[test]]` / `[[bench]]` and `path`. Their
modules can be beside them, and so can unit tests, which stay modules of the code they test:
`#[cfg(test)] #[path = "__tests__/grab.rs"] mod tests;`. A file there that nothing compiles is reported. Packages do
not use `tests/`, `benches/`, `examples/` or `crates/` directories. `package-manifest` checks:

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

### One crate

With `crate` set in the root `package.json`, a Rust package has no `Cargo.toml`. Every package is a module of one
crate, and nobody draws a crate boundary:

```json
{ "flatcap": { "crate": { "name": "demo", "attributes": ["recursion_limit = \"512\""] } } }
```

`attributes` are the inner attributes of that crate, for what Rust accepts only at the root of one. A package says what
it needs in the `cargo` field of its `package.json`:

```json
{
  "name": "@-/org.example.frame.tick",
  "type": "module",
  "cargo": {
    "dependencies": {
      "@-/org.example.frame.clock": "workspace:*",
      "serde": "catalog:",
      "rayon": { "workspace": true, "features": ["web_spin_lock"] }
    },
    "target": {
      "cfg(target_os = \"android\")": { "dependencies": { "@-/org.example.jvm": "workspace:*" } }
    }
  }
}
```

The field takes Cargo's own keys: `dependencies`, `dev-dependencies`, `build-dependencies`, `target`, `features`, `bin`,
`test`, `bench`, `example`, and `build` and `metadata` under `package`. A package of the workspace is listed by its
package name, with `"workspace:*"` or an object with `features`, `default-features` or `optional`. Any other crate is
listed as `"catalog:"` (its version is in the root `[workspace.dependencies]`), a version, or an object. Paths are
relative to the package. All packages share one `Cargo.toml`, so a library has the same version and source in each. If
one package wants its default features, all have them; other features are on only with a package that lists them.

`flatcap generate` writes these files:

| File in `packagesDir`         | What it is                                                                          |
| ----------------------------- | ----------------------------------------------------------------------------------- |
| `Cargo.toml`                  | The crate, with each package as a Cargo feature.                                    |
| `-lib.rs`                     | A `mod` for each package.                                                           |
| `-tests.rs`                   | The tests in `__tests__/` folders, as one program. A `test` with keys other than `name` and `path` stays one of its own. |
| `-build.rs`                   | Runs the `build.rs` of each package that has one.                                   |
| `-packages.rs` in a package   | The `use` lines for the packages it lists.                                          |
| `-apps/`                      | What crates outside `packagesDir` depend on.                                        |
| `-crates/`                    | With `split`, the crates that the packages are split into.                          |

Tools that work with one package at a time find them in the crate's `[package.metadata.flatcap]`, which `cargo metadata`
prints: for each module, its package's `name`, `path` and own `metadata`, and with `split` the `crate` it is in.

**Naming packages.** Rust files name another package as `super::<its crate name>`, wherever it is. The entry file takes
in the `use` lines behind that name:

```rust
include!("-packages.rs");

mod step;
pub use step::step;
```

The entry file can re-export a package as a whole, as in `pub use org_example_clock as clock;`: that line of
`-packages.rs` is then a `pub use`. A package can be used only by those that list it, and its private names stay its
own, because it is a module and rustc checks it. A package that is only for some platforms starts its `+.rs` with
`#![cfg(…)]`.

A macro for other packages keeps `#[macro_export]` and has a `pub use` below it, which makes it one more item of its
package. `$crate` is the crate that all packages share, so the macro names its own package with it:

```rust
#[macro_export]
macro_rules! seconds {
    ($value:expr) => {
        $crate::org_example_clock::Duration::from_secs($value)
    };
}
pub use seconds;
```

**Apps.** A crate that something builds or runs is hand-written, outside `packagesDir`: an app, a library that another
language links, a procedural macro. It lists the packages it uses as features, and names them through the crate:

```toml
[dependencies]
demo = { workspace = true, features = ["org_example_window"] }
```

```rust
use demo::org_example_window::open;
```

It gets those packages, what they need on the platform it is built for, and the libraries of those, and nothing else.
`flatcap check` reports a package that the code uses and the list lacks, which `--fix` adds, and one that is listed and
not used. A package's default features have a feature of their own, `org_example_window+default`.

A feature of the app can turn a package on too, for builds that do without it otherwise. Such a package stays out of the
list, and `flatcap check` counts it as listed:

```toml
[features]
extra = ["demo/org_example_window"]
```

Cargo then takes it on every platform. A package for one platform goes in the list of that platform's dependencies.

Apps use packages, never the other way around: a package cannot list a crate that uses packages, not even for its
tests. A test that needs an app belongs to the app.

**One package at a time.** `flatcap cargo` runs Cargo on some packages with what they need, and leaves the rest of the
crate out:

```sh
flatcap cargo check org.example.frame.tick
flatcap cargo test tick                       # by the end of its path, if only one matches
flatcap cargo clippy --changed                # packages with uncommitted changes
flatcap cargo test --changed=main -- --release
flatcap cargo check --all
```

It generates first. `test` runs only the tests of the packages you name, or those you give a part of the name of. What
follows `--` goes to Cargo: `--test` takes the name that `package.json` gives a test, and paths are relative to your
folder, which is also where `run` starts a program. With `--quiet`, flatcap prints nothing of its own.

**Several crates.** Rust compiles a crate as a whole, so a change to one package compiles them all again. `split` has
Cargo compile them as several crates instead, and then only those with a changed package, and those that use them:

```json
{ "flatcap": { "crate": { "name": "demo", "split": { "slices": 40 } } } }
```

| `split`            | What Cargo compiles                                                                                 |
| ------------------ | --------------------------------------------------------------------------------------------------- |
| `"none"`           | One crate. This is the default.                                                                     |
| `{ "slices": 40 }` | At most that many crates of about the same size, with packages that belong together in one.         |
| `"packages"`       | A crate for each package. Those that use each other, in their tests too, are one, and `generate` names them. |

The code is the same for each, so switching takes only the setting and `flatcap generate`. The crate `demo` keeps its name
and its features, re-exports the others, and has the programs and the tests in `__tests__/`. Doc tests, `module_path!` and
the names in logs do not change either. More crates mean less to compile after a change, and more work for Cargo in each
build, so measure what is best for your project. `Cargo.lock` lists them all.

**A `main` for unit tests.** `testMain` replaces Rust's test harness in the crates of a split:

```json
{ "flatcap": { "crate": { "name": "demo", "split": "packages", "testMain": "rexc::testing::main()" } } }
```

Each crate with a package that lists `rexc`, the crate the expression starts with, under `dev-dependencies` gets `harness = false` and a `main`
that returns it. Rust then leaves every `#[test]` out of those crates without a word, so use this only where something else runs them.

A crate with one package lists what `package.json` does, and only what is optional there is optional. In one with more,
each package is a feature that turns on what it needs. Both take in other packages by name, and only those they list.

With slices, `generate` saves which package is in which slice in `flatcap.lock`, beside the root `Cargo.toml`. Commit it.
The groups then stay as they are, and a new package does not have the others compiled again: it goes into the first slice
that uses it, or else into the last. When enough has changed, `flatcap generate --regroup` groups all packages again, as a
new number of slices does.

Some things that one crate allows do not work in several, and `generate` or the compiler says so:

- A package with `#![cfg(test)]` is not there for the tests of another crate. The same goes for a `#[cfg(test)]` item:
  give it a feature instead.
- An `impl` for a type has to be in the crate of the type or of the trait.
- A package can check only the features that it declares, not those of others.
- `#[non_exhaustive]` counts between crates.
- A macro is not in the root of `demo`: name it through its package, as `demo::org_example_clock::seconds!`.
- A `build.rs` cannot use `env!("CARGO_MANIFEST_DIR")`. If its package has programs or tests, it runs twice.

Each build script costs Cargo two more steps in every build, so only some of the crates get a `-build.rs`: those of a
package with its own `build.rs`, and those whose code, or a macro of a package that they list, has the text
`CARGO_MANIFEST_` or `CARGO_PKG_NAME`. For these the script says what holds for the shared crate. What a macro of an outside
crate makes of these variables is about the generated crate: `clap` takes the name of a program from there, for example, so
give it one with `#[command(name = "…")]`.

`flatcap cargo` picks the right crates. With Cargo itself, `check`, `clippy` and `test` take `--workspace`. Builds take
`--package demo` or, in the root `Cargo.toml`, `default-members = ["packages", "apps/*/crates/*"]`: the libraries all have
the same name, and `cargo build --workspace` warns about that.

**Too little memory.** The compiler holds the whole crate in memory. Where that does not fit, such as on a small CI
machine, use `split`, or [`cargo knife`](https://github.com/leonsilicon/cargo-knife) which compiles one crate in slices, one after the other. It
takes any Cargo command:

```sh
cargo install cargo-knife
cargo knife build --release
```

No file changes, and `Cargo.lock` does not either. Packages have to use only what others make public, as they do anyway.

**Setup.** The root `Cargo.toml` is hand-written, and needs these lines:

```toml
[workspace]
members = ["packages", "apps/*/crates/*"]

[workspace.package]
edition = "2024"

[workspace.dependencies]
demo = { package = "demo-apps", path = "packages/-apps" }
```

The packages have the keys of `[workspace.package]` and the `[workspace.lints]` of the root. Run `flatcap generate`
after installing and before Cargo; it writes only what changed. The generated files hold nothing of their own, so Git can
ignore them:

```gitignore
/packages/Cargo.toml
/packages/-*
-packages.rs
```

| Option                       | Meaning                                                                                      |
| ---------------------------- | -------------------------------------------------------------------------------------------- |
| `--check`                    | Write nothing. List the generated files that are missing or out of date, and exit with 1 if there are any. |
| `--regroup`                  | Group the packages into slices again, and save that in `flatcap.lock`.                       |
| `--settings`, `--cwd`        | As for `flatcap check`.                                                                      |

**Features and platforms.** A feature that packages declare is one of the crate, by its own name: packages that declare
the same one share it. A dependency with `"optional": true` needs a feature that turns it on, as `dep:` and its name.
Cargo cannot turn features on by platform, only dependencies. So what a package lists under `target` is a feature of its
own, such as `org_example_window+android`, and `-apps/` has a crate without code for each platform, which turns them on.
A crate that depends on `packages` itself would not get them, and is reported.

**Folders.** A package's `build.rs` runs in the folder of the package, with that folder as `CARGO_MANIFEST_DIR` in its
environment, and needs a `pub fn main`. All of them share `OUT_DIR`. Libraries that both a build script and the packages
use are always built for the build script. Tests run in `packagesDir`, and that is also what
`env!("CARGO_MANIFEST_DIR")` says: `concat!(env!("CARGO_MANIFEST_DIR"), "/org/example/clock")`.

`rust-packages` reports a `cargo` field that cannot be generated from, packages that depend on each other, stale files,
and the lists of apps. A package with its own `Cargo.toml` is reported unless that is a standalone workspace.
`movable-rust-packages` reports what rustc accepts only because all packages share a crate: `crate::`, `pub(crate)`, a
`super::` that leaves the package, a crate or package it does not list, an `impl` for another package's type, `CARGO_*`
variables, and a `pub use` of a whole package outside the entry file. It reports `env!("CARGO_MANIFEST_DIR")` without
the package's path in every Rust file of a package, `build.rs` and tests included, and a path that leads nowhere because
a package moved.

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
| `env!("CARGO_MANIFEST_DIR")`               | `concat!(env!("CARGO_MANIFEST_DIR"), "/org/example/clock")` |
| `fn main` in `build.rs`                   | `pub fn main`                                   |
| `org_example_clock::now()` in a test, a binary or an app | `demo::org_example_clock::now()`  |
| `features` of an app without a package it uses | the list with that package                 |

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
