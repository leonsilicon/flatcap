# flatcap-check

Flatcap's workspace rules as one native, parallel pass. It reports the same findings as
[`eslint-plugin-flatcap`](https://www.npmjs.com/package/eslint-plugin-flatcap) (all 14 `flatcap/*` rules, including the
Rust-package rules) from a Rust binary built on the [oxc](https://oxc.rs) parser, so a whole monorepo is checked in
about a second instead of through a JavaScript plugin that runs once per file.

```sh
npx flatcap-check                      # check the working directory
npx flatcap-check packages apps        # check some paths
npx flatcap-check --format json        # machine-readable findings
```

It also has four rules of its own that find Rust name-resolution errors without compiling anything; see
[Rust name resolution](#rust-name-resolution).

Exit status is `1` when there are findings, `0` when there are none, and `2` for a usage or installation error.

## Options

| Option                       | Meaning                                                                                      |
| ---------------------------- | -------------------------------------------------------------------------------------------- |
| `--settings <json \| @file>` | The plugin's `settings.flatcap` object (`rootDir`, `packagesDir`, `scope`, `crateOwnerPrefix`, …). |
| `--ignore-pattern <glob>`    | Gitignore-style pattern of files to skip, like Oxlint's `ignorePatterns`. Repeatable.        |
| `--cwd <dir>`                | Directory that relative paths and `rootDir` resolve against.                                 |
| `--format text \| json`      | Output format. JSON findings carry `file`, `ruleId`, `messageId`, `message`, 1-based `line`/`column` (UTF-16 columns, as ESLint reports them), `endLine`, `endColumn`, and byte offsets `start`/`end`. |
| `--rule <name>`              | Report only this rule, with or without `flatcap/`. Repeatable. `rust-resolve` selects the four Rust name-resolution rules, and then no JavaScript or TypeScript is read. |
| `--target <triple \| host>`   | For the Rust name-resolution rules, leave out code that only other platforms compile.        |
| `--no-tests`                 | For the Rust name-resolution rules, leave out test, bench and example targets and `#[cfg(test)]` code. |
| `--list-files`               | Print the files that would be checked and exit.                                              |

Files are found with `.gitignore` honoured; `node_modules` and `.git` are skipped; only JavaScript and TypeScript
sources are parsed by the file rules. The Rust name-resolution rules read the Cargo workspace that contains each
path, and `--ignore-pattern` does not apply to them. `// oxlint-disable…` and `// eslint-disable…` comments (block, `-line`, `-next-line`) suppress
findings exactly as they do in Oxlint.

## Rust name resolution

Errors that otherwise cost a full Cargo build each, found in about a second on a 600-crate workspace. Each target of
each workspace member is read with `syn`, from its root through its `mod` declarations.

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
flatcap-check --rule rust-resolve --no-tests --target host && cargo build
```

## What you lose compared with the plugin

The checker runs from the command line and in CI. It does not (yet) publish diagnostics to editors, so Flatcap
violations no longer appear inline as you type; run it from a task, a hook or CI. A language server is a planned
follow-up.

## Platforms

`flatcap-check` is a small launcher with the binaries in optional dependencies, one per platform:
`flatcap-check-darwin-arm64` and `flatcap-check-linux-x64-gnu`. There is no postinstall script. Set
`FLATCAP_CHECK_BINARY` to run a different binary.

## How it stays identical to the plugin

The Rust code is a port of the plugin, including its own import resolution (it is not `oxc_resolver`, because the
plugin's resolution of `imports`/`exports` targets is custom and the findings must match exactly). The repository's
tests run the plugin's whole test suite with every lint also run through this binary and require identical findings
(`FLATCAP_CHECK_BINARY=… node --test tests/plugin.test.js`), and `tests/differential/run.mjs` compares the two over
whole workspaces.
