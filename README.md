# Flatcap Monorepo Convention

> Name is a combination of:
>
> - **flat**: as in packages should have a flat structure (no directories)
> - en**cap**sulation: from the encapsulation concept in OOP where classes can define `protected`/`internal` and `private` variables

Rules for a flatcap monorepo:

Install [`eslint-plugin-flatcap`](./npm/eslint-plugin-flatcap/README.md) to enforce these conventions with ESLint, Oxlint, or Vite+. The recommended presets replace per-repository validation scripts.

- Package names should be in reverse DNS format, and the scope should be `-` (e.g. `@-/com.leonsilicon.myapp.component.ui.button`). These scoped packages should all live in `packages/`. The name of the package should reflect its location in the filesystem, where each path segment maps to a folder name.
- To define an **internal package**, use a path segment that starts with `_`
  - Internal packages may only be imported by packages that start with the same prefix (e.g. `@-/com.leonsilicon.myapp._context` may be imported by any package that starts with `@-/com.leonsilicon.myapp.`)
- To define a **private package**, use a path segment that starts with `__`
  - Private packages may only be imported by the parent package (e.g. `@-/com.leonsilicon.myapp.component.keyboard.__components.key` may ONLY be imported by `@-/com.leonsilicon.myapp.component.keyboard`)
- To define a **detached package**, use a path segment that starts with `+` (note that this won't be part of the package name, e.g. `com/leonsilicon/myapp/+pkg` -> `com.leonsilicon.myapp.pkg`).
  - Detached packages may NOT import any internal or private packages.
- Packages must be flat. All of a package's code files should be next to the package's `package.json` file.
  - For certain files (such as assets), you can use a folder prefixed with an at sign (e.g. `@assets`) to mark a directory as belonging to the package.
  - Files that are exported from the package must start with a `+`, and must match the exported path in the package.json `"exports"` property. `+.ts` should be used for the root (`"."`) path.
    - These `+` prefixed files should ONLY contain re-exports.
    - For simple nested path exports, you can replace slashes with double underscores (e.g. `import pkg from "@-/com.leonsilicon.myapp.lib.db/sqlite-core/migrator"` -> `com/leonsilicon/myapp/lib/db/+sqlite-core__migrator.ts` to maintain a flat package.
    - For complex nested path exports, you can use a folder named `+` and mirror the exact export structure inside that folder (without having to prefix any of those files with `+`, e.g. `com/leonsilicon/myapp/lib/db/+/sqlite-core/migrator.ts`)
  - "Internal" subpaths (e.g. exposing an internal function for testing purposes) can use a `+_` prefix, e.g. `+_core.ts` and imported via `my-pkg/_core`
- Relative imports are banned. A package should prefer using `package.json` subpath imports. The convention is to omit the extension for source code files (i.e. JavaScript/TypeScript files), and keep the extension for non-JS files (this is so it's clear when import attributes are needed for importing file extensions like `.json` ).
- The convention for files that are script entrypoints (defined in the package.json `"bin"` property) is to use a single underscore and a unique name (e.g. `_build-ios.ts`) so they can be run with `vpx/bunx/npx _build-ios`. "Internal" scripts that shouldn't be accessible repo-wide (i.e. shouldn't have a bin entry) should use a double underscore prefix (e.g. `__postinstall.ts`).
- The convention for files that should be emphasized as "private" or build-only is to use a dash as the prefix (e.g. `-utils.ts`).

Example structure:

```
packages/
  com/leonsilicon/myapp
    components/
      keyboard/
        __components/
          key/
            +.ts
            key.tsx
            package.json
        _context/
          +.ts
          +use.ts
          context.tsx
          package.json
          _build.ts
          -build-utils.ts
          __postinstall.ts
        package.json
        index.ts
        keyboard.tsx
  com/npmjs
    npm-wrapper-package/
      package.json
      +.ts
    scoped__npm-wrapper-package/
      package.json
      +.ts
      +nested.ts
      +double__nested.ts
```

`<scope>` should be equal to the `@scope` you use for your flatcap packages. In this example, it would be `leonsilicon`.

## Releasing eslint-plugin-flatcap

Bump the version in `npm/eslint-plugin-flatcap/package.json` in a commit on `main`, push it, then push `main` to
`production` (`npm run release:plugin`). The Release workflow checks and tests the plugin and publishes it to npm with
trusted publishing (no npm token), then tags the commit `eslint-plugin-flatcap@<version>`. A version already on npm is
skipped.

## flatcap-check (native checker)

`crates/flatcap-check` is a Rust port of the plugin's rules; `npm/flatcap-check` is its npm launcher, with the binaries
in `npm/flatcap-check-darwin-arm64` and `npm/flatcap-check-linux-x64-gnu`. It checks a whole workspace in one parallel
pass instead of once per linted file. See `npm/flatcap-check/README.md`. Editors lose inline Flatcap diagnostics when a
repository uses it instead of the plugin; a language server is planned.

- **Keeping it identical:** the plugin's test suite doubles as a differential test:
  `cargo build --release && FLATCAP_CHECK_BINARY=$PWD/target/release/flatcap-check node --test tests/plugin.test.js`
  (also run in CI). `node tests/differential/run.mjs --root <workspace> [--settings file.json] [--ignore glob]…` compares
  the plugin under Oxlint with the binary over a whole checkout.
- **Releasing:** bump the version in all three `npm/flatcap-check*/package.json` files (and the launcher's
  `optionalDependencies`) in a commit on `main`, then `git push origin main:production`. The Release workflow builds
  the binaries on macOS arm64 and Linux x64, publishes the platform packages and then the launcher with trusted
  publishing, and tags `flatcap-check@<version>`.
- **First release only:** npm can only trust a workflow for a package that exists, so run
  `node scripts/bootstrap-flatcap-check-packages.mjs` once (logged in to npm) to publish 0.0.0 placeholders and register
  the Release workflow as each package's trusted publisher.
