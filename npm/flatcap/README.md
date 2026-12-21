# flatcap

Checks a [Flatcap](https://github.com/leonsilicon/flatcap) monorepo: package layout, names, manifests, imports,
entrypoints and Rust packages, in one native, parallel pass. A Rust binary built on the [oxc](https://oxc.rs)
parser: a monorepo of 3,400 source files and 875 Rust crates takes about a second of processor time, spread over every core.

```sh
npm install --save-dev flatcap

npx flatcap check                      # check the working directory
npx flatcap check packages apps        # check some paths
npx flatcap check --format json        # machine-readable findings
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
| `crateOwnerPrefix`       | none                          | A path prefix left out of Cargo `[package]` names, e.g. `"org/example"`.                 |
| `crateNameSeparator`     | `"-"`                         | `"-"` or `"_"` between path segments in Cargo crate names.                               |
| `rustEntryPath`          | none                          | Enforce a specific Cargo `[lib]` entry path (e.g. `"+.rs"` or `"src/lib.rs"`), and matching `[[bin]]` directory for bin-only crates. |
| `allowRustSrcSubfolders` | `[]`                          | Package paths whose Rust source directory may still have subfolders, while migrating.    |
| `componentRoots`         | `[packagesDir]`               | Trees where `components/` folders group packages, e.g. `["apps", "packages", "www"]`.    |
| `componentFolders`       | `["components", "_components"]` | Names of those grouping folders.                                                       |
| `allowUnpackagedPaths`   | `[]`                          | Paths, relative to `rootDir`, that may hold files outside any package, while migrating.  |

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
| `flatcap/no-encapsulation-violating-imports` | `_` and `__` packages are imported only from inside their parent.                       |
| `flatcap/no-workspace-import-bypass`         | Imports go through a package's public exports, never past its boundary.             |
| `flatcap/no-undeclared-dependencies`         | Every imported package is a declared dependency.                                        |
| `flatcap/no-unresolved-imports`              | `#` imports and package subpaths resolve.                                               |
| `flatcap/no-export-from-private-file`        | Underscore script files export nothing.                                                 |
| `flatcap/public-entrypoints`                 | `+` entrypoints only re-export `#imports`.                                              |
| `flatcap/no-cross-package-reexports`         | A package never re-exports another package; only npm wrappers do.                       |
| `flatcap/private-script-files`               | `_name` scripts have a shebang, the executable bit and a `bin` entry.                   |
| `flatcap/generated-files`                    | Dash-prefixed files say they are generated, and generated files are dash-prefixed.      |

### Conventions

By default `packages/org/example/button` must declare `@-/org.example.button`. A leading `+` on a directory marks a
detached package and is omitted from its name. Packages use `type: module`, an `imports` object, a public root export,
and a README headed with the exact package name. Dependencies on other Flatcap packages use `workspace:` versions.

Code stays beside its manifest. Nested packages, `__tests__/`, `@assets/`, `generated/`, dot folders, and a `+/`
public export tree are supported. Tests may use relative imports within their owning package; they still respect
dependency declarations and package boundaries. Asset, generated, and dot folders skip file and import conventions.

`_` package segments protect a subtree to its parent scope. `__` segments restrict consumption to the parent package.
Descendant implementation packages can own their own nested helpers; sibling packages cannot bypass an outer private
boundary using a deeper `_` segment. A detached package, including its descendants, cannot consume protected or
private packages. Self-imports are allowed.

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
`_` and `__` descendants count as part of it: only it may import them, so it may re-export them.

An underscore script needs a shebang and executable permission (not checked on Windows); `_build.ts` also needs a
matching `bin._build` entry. A dash prefix marks a generated source file (`-types.ts`): `generated-files` requires
every dash-prefixed file to open with a comment that says it is generated (`// Generated by <tool>. Do not edit.`,
`// @generated`), and every file that opens with such a comment to be dash-prefixed.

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
- **Privacy:** `_` / `__` and detached-package restrictions apply to `workspace = true` dependencies on Flatcap
  crates, through `package =` renames.
- **Manifest:** Rust packages may omit TypeScript `imports` and a root `exports` entry.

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
