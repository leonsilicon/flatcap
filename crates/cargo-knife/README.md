# cargo-knife

Compiles one large crate in slices, so that it takes less memory:

```sh
cargo knife build --release     # in place of `cargo build --release`
cargo knife test --workspace
cargo knife clippy --all-targets
```

The Rust compiler holds a whole crate in memory. A tool that generates one crate from many packages keeps things simple
for the people who write the packages, but the crate can outgrow the computers that have to compile it. `cargo knife`
runs any Cargo command, and compiles such a crate as several, one after the other. Nothing else changes: the crate's
files, `Cargo.lock` and what depends on it stay as they are, and so do its messages and the names of its tests.

It works for crates that say how they can be cut, as those that
[flatcap](https://github.com/leonsilicon/flatcap) generates do. Others compile as they always do.

```sh
cargo install --git https://github.com/leonsilicon/flatcap cargo-knife
```

## How many slices

By default, there is one for each 3 MB of source that is turned on. More take less memory at a time:

```sh
cargo knife --slices 12 build
```

In a crate of 21 MB, the compiler took 12 to 15 GB for the whole, 5.8 GB for the largest of 4 slices, and 4.4 GB for the
largest of 8. The code in memory is not all that it needs, so twice as many slices do not take half the memory. Modules
that use each other stay in one slice, and that slice can be the limit.

Each slice is one run of the compiler, so with many slices a build takes a little longer, and with optimizations it can
make fewer of them across a cut.

## How it works

```
crate::a  crate::b  crate::c  crate::d          one crate

slice 1:    a
slice 2:    b, and `pub use` of all of slice 1
the crate:  c, d, and `pub use` of all of slice 2
```

`cargo knife` runs Cargo with itself in front of the compiler. When Cargo wants to have the crate compiled:

1. The modules of its root file are put in an order in which each comes after those that it uses.
2. That order is cut where the largest part is as small as it can be.
3. Each part is compiled as a crate that re-exports the one before it. So `crate::a` leads to the same module from
   everywhere. The last part gets the name and the place that Cargo expects.

For tests, each slice becomes a program with the tests in it, and Cargo gets a small program that runs them all.
`cfg(test)` is on in all of them, so tests can use what other modules have only for tests.

Another program in front of the compiler, such as sccache, still gets all other crates. Cargo can go on with what
`cargo knife` compiled, and the other way around.

## What a crate has to be like

The crate is generated, or written, with these in mind:

- Its root file has modules and nothing else, each with a `#[path]`. They are `pub`, unless no other uses them.
- Modules use only what others make public. An item that is `pub(crate)`, or an `impl` for a type of another module,
  does not reach across a cut.
- Its `Cargo.toml` lists which modules of the root file use which, in their tests too:

  ```toml
  [package.metadata.knife."src/lib.rs"]
  b = ["a"]
  c = ["a", "b"]
  ```

  The file can also be the root file of a program with tests, as in `[package.metadata.knife."tests/all.rs"]`.
- Its build script names the folder where the slices go, so that Cargo tells everything that uses the crate:

  ```rust
  println!("cargo::rustc-link-search=dependency={}", std::env::var("OUT_DIR").unwrap());
  ```

## Limits

- `cargo doc` for a crate that uses this one fails after `cargo knife check`, because Cargo does not tell it that
  folder. Use a folder of its own: `cargo doc --target-dir target/doc-only`.
- After a change in any module, all slices compile again, as the whole crate would.
- An enum or struct that is `#[non_exhaustive]` is so for the slices after its own.
- `cargo test` shows one summary for each slice.

## As a library

`cut` decides which modules go together, from their sizes and uses. `groups` finds the modules that use each other.
