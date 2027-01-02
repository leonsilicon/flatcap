//! End to end: the one crate and its module wiring generated from package.json, built with Cargo.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const WIRING: &str = "include!(\"-packages.rs\");\n\n";

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A Rust package at `packages/org/example/<location>` with a `cargo` field and source files.
fn package(root: &Path, location: &str, cargo: Value, files: &[(&str, &str)]) {
    let name = format!("@-/org.example.{}", location.replace('/', "."));
    let dir = format!("packages/org/example/{location}");
    let manifest = json!({ "name": name, "type": "module", "cargo": cargo });
    write(root, &format!("{dir}/package.json"), &manifest.to_string());
    write(root, &format!("{dir}/README.md"), &format!("# {name}\n"));
    for (file, text) in files {
        write(root, &format!("{dir}/{file}"), text);
    }
}

fn flatcap(root: &Path, args: &[&str]) -> (i32, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_flatcap"))
        .args(args)
        .args(["--cwd", root.to_str().unwrap()])
        .output()
        .unwrap();
    (
        output.status.code().unwrap(),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

fn generate(root: &Path) {
    let (status, _, stderr) = flatcap(root, &["generate"]);
    assert_eq!(status, 0, "{stderr}");
}

/// What `flatcap generate` refuses, with nothing written.
fn problems(root: &Path) -> String {
    let (status, _, stderr) = flatcap(root, &["generate"]);
    assert_eq!(status, 1, "{stderr}");
    assert!(!root.join("packages/Cargo.toml").exists());
    stderr
}

/// The rule, message id and `file:line` of each finding of the two rules about Rust packages.
fn findings(root: &Path) -> Vec<(String, String)> {
    let args = ["check", "--format", "json", "--rule", "rust-packages"];
    let (_, stdout, stderr) = flatcap(
        root,
        &[&args[..], &["--rule", "movable-rust-packages"]].concat(),
    );
    let found: Vec<Value> = serde_json::from_str(&stdout).expect(&stderr);
    let root = fs::canonicalize(root).unwrap();
    found
        .iter()
        .map(|f| {
            let file = fs::canonicalize(f["file"].as_str().unwrap()).unwrap();
            let file = file
                .strip_prefix(root.join("packages/org/example"))
                .unwrap_or(&file);
            (
                f["messageId"].as_str().unwrap().to_string(),
                format!("{}:{}", file.display(), f["line"]),
            )
        })
        .collect()
}

/// Runs Cargo, or something that does, and fails on a warning.
fn run(root: &Path, command: &mut Command) -> String {
    let output = command
        .current_dir(root)
        .env("CARGO", env!("CARGO"))
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_TARGET_DIR", root.join("target"))
        // A build cache around the outer Cargo can point these at files of its own session.
        .env_remove("RUSTC_WRAPPER")
        .env_remove("RUSTDOC")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("warning"), "{stderr}");
    String::from_utf8(output.stdout).unwrap()
}

fn cargo(root: &Path, args: &[&str]) -> String {
    run(root, Command::new(env!("CARGO")).args(args))
}

/// `flatcap cargo` in a folder of the workspace.
fn view(folder: &Path, args: &[&str]) -> String {
    let root = folder
        .ancestors()
        .find(|dir| dir.join("Cargo.lock").exists() || dir.join("packages").exists())
        .unwrap()
        .to_path_buf();
    let mut command = Command::new(env!("CARGO_BIN_EXE_flatcap"));
    let output = command
        .arg("cargo")
        .args(args)
        .current_dir(folder)
        .env("CARGO", env!("CARGO"))
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_TARGET_DIR", root.join("target"))
        .env_remove("RUSTC_WRAPPER")
        .env_remove("RUSTDOC")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{stderr}\n{stdout}");
    assert!(!stderr.contains("warning"), "{stderr}");
    format!("{stderr}{stdout}")
}

/// Every file of a package that a person writes, except package.json.
fn sources(root: &Path) -> BTreeMap<PathBuf, String> {
    fn visit(dir: &Path, out: &mut BTreeMap<PathBuf, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_string();
            if path.is_dir() {
                visit(&path, out);
            } else if name != "package.json" && !name.starts_with('-') {
                out.insert(path.clone(), fs::read_to_string(&path).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(&root.join("packages/org"), &mut out);
    out
}

/// The root package.json, with more keys in its `crate` setting.
fn settings(root: &Path, more: &str) {
    let text = format!(
        r#"{{"private":true,"type":"module","workspaces":["packages/**"],"flatcap":{{"crate":{{"name":"demo"{more}}}}}}}"#
    );
    write(root, "package.json", &text);
}

fn root() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    settings(dir.path(), "");
    write(
        dir.path(),
        "Cargo.toml",
        "[workspace]\nresolver = \"3\"\nmembers = [\"packages\"]\n\n[workspace.package]\nedition = \"2024\"\n\n[workspace.lints.rust]\nunused = \"warn\"\n",
    );
    dir
}

fn read(root: &Path, file: &str) -> String {
    fs::read_to_string(root.join(file)).unwrap_or_else(|error| panic!("{file}: {error}"))
}

/// The generated Cargo.toml, which has to be one that Cargo can read.
fn manifest(root: &Path) -> toml::Table {
    read(root, "packages/Cargo.toml").parse().unwrap()
}

/// A feature of the generated Cargo.toml.
fn feature(root: &Path, name: &str) -> Vec<String> {
    let manifest = manifest(root);
    let list = manifest["features"][name].as_array().unwrap();
    list.iter()
        .map(|item| item.as_str().unwrap().to_string())
        .collect()
}

/// An app that uses `frame/tick`, a module of `frame` beside the internal `frame/_menu`.
fn workspace() -> tempfile::TempDir {
    let dir = root();
    let root = dir.path();
    package(
        root,
        "util",
        json!({}),
        &[("+.rs", "pub fn double(n: u32) -> u32 {\n    n * 2\n}\n")],
    );
    package(
        root,
        "frame",
        uses(&["frame._menu"]),
        &[
            ("+.rs", &format!("{WIRING}mod session;\npub use session::Session;\n")),
            (
                "session.rs",
                "use super::org_example_frame__menu::Route;\n\npub struct Session(pub u32);\n\nimpl Session {\n    pub fn start() -> Self {\n        Self(Route::Home as u32 + 1)\n    }\n}\n",
            ),
        ],
    );
    package(
        root,
        "frame/_menu",
        json!({}),
        &[
            ("+.rs", "mod route;\npub use route::Route;\n"),
            ("route.rs", "pub enum Route {\n    Home = 20,\n}\n"),
        ],
    );
    package(root, "frame/tick", tick(), &[
        ("+.rs", &format!("{WIRING}mod step;\npub use step::step;\n")),
        (
            "step.rs",
            "use super::{org_example_frame::Session, org_example_frame__menu::Route, org_example_util};\n\npub fn step() -> u32 {\n    let _ = Route::Home;\n    org_example_util::double(Session::start().0)\n}\n\n#[cfg(test)]\nmod tests {\n    use super::{super::org_example_testing::EXPECTED, step};\n\n    #[test]\n    fn steps() {\n        assert_eq!(step(), EXPECTED);\n    }\n}\n",
        ),
    ]);
    package(
        root,
        "testing",
        json!({}),
        &[("+.rs", "pub const EXPECTED: u32 = 42;\n")],
    );
    package(
        root,
        "app",
        json!({
            "dependencies": { "@-/org.example.frame.tick": "workspace:*" },
            "test": [{ "name": "run", "path": "__tests__/run.rs" }],
        }),
        &[
            ("+.rs", &format!("{WIRING}mod run;\npub use run::run;\n")),
            ("run.rs", "use super::org_example_frame_tick::step;\n\npub fn run() -> u32 {\n    step()\n}\n"),
            ("__tests__/run.rs", "#[test]\nfn runs() {\n    assert_eq!(demo::org_example_app::run(), 42);\n}\n"),
        ],
    );
    dir
}

/// The `cargo` field of a package that uses these.
fn uses(names: &[&str]) -> Value {
    let list = names
        .iter()
        .map(|n| (format!("@-/org.example.{n}"), json!("workspace:*")));
    json!({ "dependencies": Value::Object(list.collect()) })
}

fn tick() -> Value {
    let mut cargo = uses(&["frame", "frame._menu", "util"]);
    cargo["dev-dependencies"] = json!({ "@-/org.example.testing": "workspace:*" });
    cargo
}

#[test]
fn every_package_is_a_module_of_one_crate() {
    let dir = workspace();
    let root = dir.path();
    let before = sources(root);
    let (status, stale, _) = flatcap(root, &["generate", "--check"]);
    assert_eq!(status, 1);
    assert!(stale.contains("packages/Cargo.toml"), "{stale}");
    generate(root);
    assert_eq!(flatcap(root, &["generate", "--check"]).0, 0);
    assert_eq!(findings(root), []);
    assert_eq!(sources(root), before);
    assert_eq!(
        read(root, "packages/-lib.rs").split("\n\n").nth(1).unwrap(),
        "#[cfg(feature = \"org_example_app\")]\n#[path = \"org/example/app/+.rs\"]\npub mod org_example_app;"
    );
    assert_eq!(
        feature(root, "org_example_frame_tick"),
        [
            "org_example_frame",
            "org_example_frame_menu",
            "org_example_util"
        ]
    );
    let tests = cargo(root, &["test", "--workspace"]);
    assert!(
        tests.contains("org_example_frame_tick::step::tests::steps ... ok"),
        "{tests}"
    );
    assert!(
        tests.contains("org_example_app::run::runs ... ok"),
        "{tests}"
    );
}

#[test]
fn the_shared_crate_is_no_package_without_a_manifest() {
    let dir = workspace();
    let root = dir.path();
    let manifest = read(root, "Cargo.toml");
    write(
        root,
        "Cargo.toml",
        &format!("{}\n[workspace.dependencies]\nshared = {{ package = \"shared-apps\", path = \"packages/-apps\" }}\n", manifest.replace("resolver", "exclude = [\"packages/org/example/lints\"]\nresolver")),
    );
    // The workspace is checked once a package keeps a Cargo.toml, here for a workspace of its own.
    let lints = "packages/org/example/lints";
    write(
        root,
        &format!("{lints}/package.json"),
        "{ \"name\": \"@-/org.example.lints\", \"type\": \"module\" }",
    );
    write(
        root,
        &format!("{lints}/README.md"),
        "# @-/org.example.lints\n",
    );
    write(root, &format!("{lints}/+.rs"), "");
    write(
        root,
        &format!("{lints}/Cargo.toml"),
        "[package]\nname = \"lints\"\n\n[lib]\npath = \"+.rs\"\n\n[workspace]\n",
    );
    generate(root);
    let args = ["check", "--rule", "package-manifest", "--format", "json"];
    let (_, found, stderr) = flatcap(root, &args);
    let found: Vec<Value> = serde_json::from_str(&found).expect(&stderr);
    let of_root: Vec<_> = found
        .iter()
        .filter(|f| !f["file"].as_str().unwrap().ends_with("package.json"))
        .collect();
    assert!(of_root.is_empty(), "{of_root:?}");
}

#[test]
fn generated_files_that_git_ignores_are_kept_up_to_date() {
    let dir = workspace();
    let root = dir.path();
    write(
        root,
        ".gitignore",
        "/packages/Cargo.toml\n/packages/-*.rs\n-packages.rs\n/packages/org/example/ignored/\n",
    );
    // Git leaves this package out, so it is no part of the workspace.
    package(root, "ignored", json!({}), &[("+.rs", "")]);
    generate(root);
    assert!(!read(root, "packages/-lib.rs").contains("ignored"));
    assert_eq!(flatcap(root, &["generate", "--check"]).0, 0);
    let wiring = root.join("packages/org/example/frame/-packages.rs");
    let expected = fs::read_to_string(&wiring).unwrap();
    fs::write(&wiring, expected.replace("menu", "menus")).unwrap();
    let (status, stale, _) = flatcap(root, &["generate", "--check"]);
    assert_eq!(
        (status, stale.trim()),
        (1, "packages/org/example/frame/-packages.rs")
    );
    let args = ["check", "--rule", "rust-packages", "--format", "json"];
    let found = flatcap(root, &args).1;
    assert!(found.contains("staleRustPackages"), "{found}");

    // app has the only test, so the target for tests goes with it.
    assert!(root.join("packages/-tests.rs").exists());
    fs::remove_dir_all(root.join("packages/org/example/app")).unwrap();
    generate(root);
    assert_eq!(fs::read_to_string(&wiring).unwrap(), expected);
    assert!(!root.join("packages/-tests.rs").exists());
    assert!(!read(root, "packages/Cargo.toml").contains("org_example_app"));
    assert_eq!(flatcap(root, &["generate", "--check"]).0, 0);

    // A package that lists nothing any more needs no wiring.
    package(root, "frame", json!({}), &[("+.rs", "")]);
    generate(root);
    assert!(!wiring.exists());
}

#[test]
fn rustfmt_reaches_the_packages_and_leaves_generated_files_alone() {
    let dir = workspace();
    let root = dir.path();
    generate(root);
    let format = || {
        let output = Command::new("rustfmt")
            .args(["--edition", "2024", "--check", "-l"])
            .args(["packages/-lib.rs", "packages/-tests.rs"])
            .current_dir(root)
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(format(), "");
    let session = "packages/org/example/frame/session.rs";
    write(root, session, "pub   struct Session(pub u32);\n");
    assert!(format().contains("frame/session.rs"));
}

#[test]
fn the_manifest_carries_every_cargo_key() {
    let dir = root();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"packages\"]\n[workspace.package]\nedition = \"2024\"\nversion = \"1.2.3\"\nlicense = \"MIT\"\n[workspace.dependencies]\nserde = \"1\"\n",
    );
    package(
        root,
        "util",
        json!({
            "features": { "default": ["quick"], "fast": ["bytes/std"], "quick": [] },
            "dependencies": { "bytes": "1" },
        }),
        &[("+.rs", "")],
    );
    package(
        root,
        "native",
        json!({
            "package": { "metadata": { "docs.rs": { "all-features": true } } },
            "bin": [{ "name": "native", "path": "_native.rs", "required-features": ["cli"] }],
            "test": [
                { "name": "it", "path": "__tests__/it.rs" },
                { "name": "by-hand", "path": "__tests__/by-hand.rs", "harness": false },
            ],
            "features": {
                "cli": ["dep:clap", "@-/org.example.util/fast"],
                "fast": ["org-example-util/fast", "cli"],
            },
            "dependencies": {
                "clap": { "version": "4", "optional": true },
                "serde": { "workspace": true, "features": ["derive"] },
                "@-/org.example.util": { "features": ["quick"] },
            },
            "dev-dependencies": { "tempfile": "3" },
            "build-dependencies": { "cc": "1.0" },
            "target": { "cfg(target_os = \"macos\")": { "dependencies": { "serde": "catalog:" } } },
        }),
        &[
            ("+.rs", WIRING),
            ("_native.rs", "fn main() {}\n"),
            ("build.rs", "pub fn main() {}\n"),
            ("__tests__/it.rs", ""),
            ("__tests__/by-hand.rs", "fn main() {}\n"),
        ],
    );
    generate(root);
    let text = read(root, "packages/Cargo.toml");
    assert_eq!(
        text,
        r#"# Generated by flatcap from the package.json of 2 packages. Do not edit.
[package]
name = "demo"
version.workspace = true
edition.workspace = true
license.workspace = true
build = "-build.rs"
exclude = ["node_modules"]

[package.metadata.flatcap]
org_example_native = { name = "@-/org.example.native", path = "org/example/native", metadata = { "docs.rs" = { all-features = true } } }
org_example_util = { name = "@-/org.example.util", path = "org/example/util" }

[package.metadata.knife."-lib.rs"]
org_example_native = ["org_example_util"]

[package.metadata.knife."-tests.rs"]

[lib]
path = "-lib.rs"

[[bin]]
name = "native"
path = "org/example/native/_native.rs"
required-features = ["org_example_native", "cli"]

[[test]]
name = "org_example_native_by_hand"
path = "org/example/native/__tests__/by-hand.rs"
harness = false
required-features = ["org_example_native"]

[[test]]
path = "-tests.rs"
name = "packages"

[features]
default = ["all-packages", "all-libraries"]
all-packages = ["org_example_native", "org_example_util", "org_example_util+default"]
all-libraries = ["dep:bytes", "dep:cc", "dep:clap", "dep:serde", "serde?/derive"]
cli = ["fast", "dep:clap"]
fast = ["cli", "bytes?/std"]
org_example_native = ["org_example_util", "org_example_util+default", "quick", "dep:cc", "dep:serde", "serde?/derive"]
org_example_util = ["dep:bytes"]
"org_example_util+default" = ["quick"]
quick = []

[dependencies]
bytes = { version = "1", optional = true }
clap = { version = "4", optional = true }
serde = { workspace = true, optional = true }

[dev-dependencies]
tempfile = "3"

[build-dependencies]
cc = { version = "1.0", optional = true }

[target.'cfg(target_os = "macos")'.dependencies]
serde = { workspace = true, optional = true }

[lints.cargo]
unused_dependencies = "allow"
"#
    );
    manifest(root);
}

#[test]
fn packages_share_the_dependencies_of_the_crate() {
    let dir = root();
    let root = dir.path();
    package(
        root,
        "a",
        json!({ "dependencies": { "serde": { "version": "1", "features": ["derive"] }, "@-/org.example.a.b": "workspace:*" } }),
        &[("+.rs", WIRING)],
    );
    let nested = |spec: Value| {
        package(
            root,
            "a/b",
            json!({ "target": { "cfg(unix)": { "dependencies": { "libc": "0.2" } } }, "dependencies": { "serde": spec } }),
            &[("+.rs", "")],
        )
    };
    nested(json!({ "version": "2" }));
    let refused = problems(root);
    assert!(
        refused.contains("list serde with the same version and source as @-/org.example.a does"),
        "{refused}"
    );
    // a wants serde's default features, so the crate has them.
    nested(json!({ "version": "1", "default-features": false, "features": ["rc", "derive"] }));
    generate(root);
    let text = read(root, "packages/Cargo.toml");
    for expected in [
        "serde = { version = \"1\", features = [\"derive\"], optional = true }",
        "[target.'cfg(unix)'.dependencies]\nlibc = { version = \"0.2\", optional = true }",
        // What only one of them wants is there only with that package.
        "org_example_a = [\"org_example_a_b\", \"dep:serde\"]",
        "org_example_a_b = [\"dep:libc\", \"dep:serde\", \"serde?/rc\"]",
        "all-libraries = [\"dep:libc\", \"dep:serde\", \"serde?/rc\"]",
    ] {
        assert!(text.contains(expected), "{expected}\n---\n{text}");
    }
}

#[test]
fn conditional_dependencies_are_conditional_in_the_wiring() {
    let dir = root();
    let root = dir.path();
    package(root, "util", json!({}), &[("+.rs", "")]);
    package(root, "gpu", json!({}), &[("+.rs", "")]);
    let a = |features: Value| {
        package(
            root,
            "a",
            json!({
                "features": features,
                "dependencies": { "@-/org.example.gpu": { "optional": true } },
                "dev-dependencies": { "@-/org.example.util": "workspace:*" },
                "target": { "cfg(windows)": { "dependencies": { "@-/org.example.util": "workspace:*" } } },
            }),
            &[("+.rs", WIRING)],
        );
    };
    a(json!({}));
    let refused = problems(root);
    assert!(
        refused.contains("@-/org.example.gpu is optional, but no feature of this package has"),
        "{refused}"
    );
    a(json!({ "gpu": ["dep:@-/org.example.gpu"] }));
    generate(root);
    assert_eq!(
        read(root, "packages/org/example/a/-packages.rs"),
        "// Generated by flatcap from package.json. Do not edit.\n\n#[cfg(feature = \"gpu\")]\n#[allow(unused_imports, hidden_glob_reexports)]\nuse crate::org_example_gpu;\n\n#[cfg(any(test, windows))]\n#[allow(unused_imports, hidden_glob_reexports)]\nuse crate::org_example_util;\n"
    );
    assert_eq!(feature(root, "gpu"), ["org_example_gpu"]);
    assert_eq!(feature(root, "org_example_a"), [""; 0]);
    assert_eq!(feature(root, "org_example_a+windows"), ["org_example_util"]);
    cargo(root, &["check", "--features", "gpu"]);
    let shown = view(root, &["check", "a", "--", "--features", "gpu"]);
    assert!(shown.contains("with 1 package that it needs"), "{shown}");
}

#[test]
fn what_cannot_be_generated_is_explained() {
    let dir = root();
    let root = dir.path();
    package(root, "a", json!({ "crate": true }), &[("+.rs", WIRING)]);
    package(root, "a/_inner", json!({}), &[("+.rs", "")]);
    package(
        root,
        "b",
        json!({
            "profile": {},
            "lib": { "crate-type": ["cdylib"] },
            "lints": { "workspace": true },
            "package": { "name": "b" },
            "features": { "all-packages": [], "x": ["y", "@-/org.example.a/z"] },
            "dependencies": {
                "@-/org.example.a._inner": "workspace:*",
                "@-/org.example.a": { "public": true, "features": ["w"] },
                "@-/org.example.missing": "workspace:*",
                "org-example-a": "1",
                "serde": "catalog:",
                "local": { "path": "../local" },
            },
            "target": { "x86_64-pc-windows-msvc": { "dependencies": {} } },
        }),
        &[("+.rs", "")],
    );
    write(
        root,
        "packages/org/example/c/package.json",
        r#"{"name":"@-/org.example.c"}"#,
    );
    write(
        root,
        "packages/org/example/c/Cargo.toml",
        "[package]\nname = \"c\"\n",
    );
    let refused = problems(root);
    for expected in [
        "a/package.json: cargo.crate is not a key flatcap knows",
        "b/package.json: cargo.profile is not a key flatcap knows",
        "b/package.json: remove cargo.lib: every package is a module of the crate demo",
        "b/package.json: remove cargo.lints",
        "b/package.json: remove cargo.package.name",
        "@-/org.example.a._inner is protected to @-/org.example.a and its descendants",
        "@-/org.example.a is a module of the same crate, so public has no effect there",
        "@-/org.example.a has no feature w",
        "cargo.features: all-packages is a name that flatcap uses",
        "cargo.features: y is neither a feature of this package nor of one it lists",
        "@-/org.example.a/z is neither a feature of this package nor of one it lists",
        "cargo.target: write x86_64-pc-windows-msvc as a cfg(…) expression",
        "@-/org.example.missing is not a package of this workspace",
        "list org-example-a as @-/org.example.a",
        "serde is missing from the root [workspace.dependencies]",
        "local must not set path",
        "b/package.json: +.rs must have the line include!(\"-packages.rs\");",
        "c/package.json: move Cargo.toml into the cargo field",
    ] {
        assert!(
            refused.contains(expected),
            "{expected}\n--- in ---\n{refused}"
        );
    }
}

#[test]
fn names_that_would_clash_in_one_crate_are_refused() {
    let dir = root();
    let root = dir.path();
    let bin = |features: Value| json!({ "bin": [{ "name": "tool", "path": "_tool.rs" }], "features": features });
    let files = [("+.rs", ""), ("_tool.rs", "fn main() {}\n")];
    package(root, "a", bin(json!({ "org_example_b": [] })), &files);
    package(root, "b", bin(json!({})), &files);
    package(root, "c/_d", json!({}), &[("+.rs", "")]);
    package(root, "c/d", json!({}), &[("+.rs", "")]);
    let refused = problems(root);
    for expected in [
        "b/package.json: its cargo.bin tool has the same name as @-/org.example.a; rename one",
        "b/package.json: it has the name of a cargo.features entry as @-/org.example.a; rename one",
        "c/d/package.json: its Rust module would have the same name as @-/org.example.c._d",
    ] {
        assert!(
            refused.contains(expected),
            "{expected}\n--- in ---\n{refused}"
        );
    }
}

#[test]
fn folders_may_depend_on_each_other_and_packages_may_not() {
    let dir = root();
    let root = dir.path();
    // a/part uses b, and b uses a. No crate boundary turns that into a circle.
    package(root, "a", uses(&["a.leaf"]), &[("+.rs", WIRING)]);
    package(root, "a/leaf", json!({}), &[("+.rs", "")]);
    package(root, "a/part", uses(&["b"]), &[("+.rs", WIRING)]);
    package(root, "b", uses(&["a"]), &[("+.rs", WIRING)]);
    generate(root);
    cargo(root, &["check", "--workspace"]);

    package(root, "a/leaf", uses(&["b"]), &[("+.rs", WIRING)]);
    let (status, _, refused) = flatcap(root, &["generate"]);
    assert_eq!(status, 1);
    assert!(refused.contains("these packages depend on each other: @-/org.example.a -> @-/org.example.a.leaf -> @-/org.example.b -> @-/org.example.a"), "{refused}");
}

#[test]
fn the_tests_of_a_package_may_use_what_uses_it() {
    let dir = root();
    let root = dir.path();
    // a's tests use a/testing, which uses a.
    let code = "mod code;\npub use code::take;\n";
    let source = "use super::org_example_a_other::Other;\n\npub fn take(_: Other) {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn takes() {\n        super::take(super::super::org_example_a_testing::make());\n    }\n}\n";
    let mut cargo_field = uses(&["a.other"]);
    cargo_field["dev-dependencies"] = json!({ "@-/org.example.a.testing": "workspace:*" });
    package(
        root,
        "a",
        cargo_field,
        &[("+.rs", &format!("{WIRING}{code}")), ("code.rs", source)],
    );
    package(
        root,
        "a/other",
        json!({}),
        &[("+.rs", "pub struct Other;\n")],
    );
    let make = "pub fn make() -> org_example_a_other::Other {\n    org_example_a::take(org_example_a_other::Other);\n    org_example_a_other::Other\n}\n";
    package(
        root,
        "a/testing",
        uses(&["a", "a.other"]),
        &[("+.rs", &format!("{WIRING}{make}"))],
    );
    generate(root);
    let named = "org_example_a::code::tests::takes ... ok";
    assert!(cargo(root, &["test", "--workspace"]).contains(named));
    // Its tests alone need a/testing, which it does not turn on itself.
    assert_eq!(feature(root, "org_example_a"), ["org_example_a_other"]);
    let folder = root.join("packages/org/example/a");
    let tests = view(&folder, &["test"]);
    assert_eq!(
        view(&folder, &["t"]).matches(" ... ok").count(),
        tests.matches(" ... ok").count()
    );
    assert!(tests.contains(named), "{tests}");
    assert!(tests.contains("with 2 packages that it needs"), "{tests}");
    let checked = view(&folder, &["check"]);
    assert!(
        checked.contains("with 1 package that it needs"),
        "{checked}"
    );
}

/// A crate outside packagesDir, with the features it takes.
fn app(root: &Path, dependencies: &str, main: &str) {
    write(
        root,
        "Cargo.toml",
        "[workspace]\nresolver = \"3\"\nmembers = [\"packages\", \"apps/*/crates/*\"]\n\n[workspace.package]\nedition = \"2024\"\n\n[workspace.dependencies]\ndemo = { package = \"demo-apps\", path = \"packages/-apps\" }\n",
    );
    let manifest = format!("[package]\nname = \"app\"\nedition.workspace = true\n\n{dependencies}");
    write(root, "apps/one/crates/app/Cargo.toml", &manifest);
    write(root, "apps/one/crates/app/src/main.rs", main);
}

#[test]
fn a_crate_outside_the_packages_lists_the_ones_it_uses() {
    let dir = root();
    let root = dir.path();
    let number = |n: u32| format!("pub fn n() -> u32 {{\n    {n}\n}}\n");
    package(
        root,
        "a",
        uses(&["a.b"]),
        &[(
            "+.rs",
            &format!("{WIRING}pub fn n() -> u32 {{\n    org_example_a_b::n() + 1\n}}\n"),
        )],
    );
    package(root, "a/b", json!({}), &[("+.rs", &number(7))]);
    package(root, "a/c", json!({}), &[("+.rs", &number(1))]);
    // This one would not compile, and the app has nothing to do with it.
    package(
        root,
        "broken",
        json!({}),
        &[("+.rs", "compile_error!(\"broken\");\n")],
    );
    app(
        root,
        "[dependencies]\n# The packages.\ndemo = { workspace = true, features = [\"org_example_a_c\"] } # these\n",
        "use demo::{org_example_a as a, org_example_a_b::n};\n\nfn main() {\n    println!(\"{}\", a::n() + n() + ::org_example_a_b::n());\n}\n",
    );
    let before = read(root, "apps/one/crates/app/Cargo.toml");
    let args = [
        "check",
        "--rule",
        "rust-packages",
        "--rule",
        "movable-rust-packages",
    ];
    let (_, shown, _) = flatcap(root, &args);
    for expected in [
        "the features of dependencies.demo must list the packages the code uses: add org_example_a, org_example_a_b.",
        "the features of dependencies.demo list packages that the code does not use: remove org_example_a_c.",
        "org_example_a_b is a module, not a crate: write demo::org_example_a_b.",
    ] {
        assert!(shown.contains(expected), "{expected}\n---\n{shown}");
    }
    fix(root);
    assert_eq!(
        read(root, "apps/one/crates/app/Cargo.toml"),
        before.replace(
            "[\"org_example_a_c\"]",
            "[\"org_example_a_c\", \"org_example_a\", \"org_example_a_b\"]"
        )
    );
    generate(root);
    assert_eq!(cargo(root, &["run", "-p", "app"]), "22\n");

    // Its tests can have a list of their own.
    let tested = "[dependencies]\ndemo = { workspace = true, features = [\"org_example_a\"] }\n\n[dev-dependencies]\ndemo = { workspace = true, features = [] }\n";
    app(
        root,
        tested,
        "fn main() {\n    demo::org_example_a::n();\n}\n",
    );
    write(
        root,
        "apps/one/crates/app/tests/it.rs",
        "#[test]\nfn it() {\n    assert_eq!(demo::org_example_a_c::n(), 1);\n}\n",
    );
    let (_, shown, _) = flatcap(root, &args);
    assert!(shown.contains("the features of dev-dependencies.demo must list the packages the code uses: add org_example_a_c."), "{shown}");
    fix(root);
    assert_eq!(flatcap(root, &args).0, 0);
    assert!(cargo(root, &["test", "-p", "app"]).contains("it ... ok"));

    // A feature of the app can turn a package on, and builds without it do without the package.
    let switched = "[features]\nextra = [\"demo/org_example_a_c\"]\n\n[dependencies]\ndemo = { workspace = true, features = [\"org_example_a\"] }\n";
    let main = "fn main() {\n    println!(\"{}\", demo::org_example_a::n());\n    #[cfg(feature = \"extra\")]\n    println!(\"{}\", demo::org_example_a_c::n());\n}\n";
    app(root, switched, main);
    fs::remove_dir_all(root.join("apps/one/crates/app/tests")).unwrap();
    let manifest = read(root, "apps/one/crates/app/Cargo.toml");
    let (code, shown, _) = flatcap(root, &args);
    assert_eq!(code, 0, "{shown}");
    fix(root);
    assert_eq!(read(root, "apps/one/crates/app/Cargo.toml"), manifest);
    assert_eq!(cargo(root, &["run", "-p", "app"]), "8\n");
    let extra = ["run", "-p", "app", "--features", "extra"];
    assert_eq!(cargo(root, &extra), "8\n1\n");
    // Those of another dependency are not packages.
    app(root, &switched.replace("\"demo/", "\"other/"), main);
    let (_, shown, _) = flatcap(root, &args);
    assert!(
        shown.contains("must list the packages the code uses: add org_example_a_c."),
        "{shown}"
    );

    // One that is there for what it does on its own, written as the message says, compiles without a warning.
    let alone = "[dependencies]\ndemo = { workspace = true, features = [\"org_example_a_c\"] }\n";
    app(root, alone, "fn main() {}\n");
    let (_, shown, _) = flatcap(root, &args);
    let line = "#[allow(unused_imports)] use demo::org_example_a_c as _;";
    assert!(shown.contains(line), "{shown}");
    app(
        root,
        alone,
        &format!("#![deny(warnings)]\n{line}\nfn main() {{}}\n"),
    );
    let (code, shown, _) = flatcap(root, &args);
    assert_eq!(code, 0, "{shown}");
    cargo(root, &["run", "-p", "app"]);

    // The crate with all of them does not follow the platform.
    app(
        root,
        "[dependencies]\ndemo = { path = \"../../../../packages\" }\n",
        "fn main() {\n    demo::org_example_a_c::n();\n}\n",
    );
    let (_, shown, _) = flatcap(root, &args);
    assert!(
        shown.contains("dependencies.demo takes the packages of every platform. Depend on packages/-apps instead"),
        "{shown}"
    );
}

#[test]
fn a_package_cannot_use_an_app() {
    let dir = root();
    let root = dir.path();
    package(root, "a", json!({}), &[("+.rs", "")]);
    let krate = |name: &str, dependencies: &str| {
        let manifest = format!("[package]\nname = \"{name}\"\nedition.workspace = true\n\n[lib]\npath = \"+.rs\"\n\n{dependencies}");
        write(
            root,
            &format!("apps/one/crates/{name}/Cargo.toml"),
            &manifest,
        );
        write(root, &format!("apps/one/crates/{name}/+.rs"), "");
    };
    krate(
        "server",
        "[dependencies]\ndemo = { workspace = true, features = [\"org_example_a\"] }\n",
    );
    krate(
        "client",
        "[target.'cfg(unix)'.dependencies]\nserver = { path = \"../server\" }\n",
    );
    krate(
        "plain",
        "[dev-dependencies]\ndemo = { workspace = true, features = [] }\n",
    );
    let entries = ["server", "client", "plain"]
        .map(|name| format!("{name} = {{ path = \"apps/one/crates/{name}\" }}\n"));
    let manifest = read(root, "Cargo.toml");
    write(
        root,
        "Cargo.toml",
        &format!(
            "{manifest}\n[workspace.dependencies]\ndemo = {{ package = \"demo-apps\", path = \"packages/-apps\" }}\n{}",
            entries.concat()
        ),
    );
    package(
        root,
        "b",
        json!({ "dev-dependencies": { "server": "catalog:", "client": "catalog:", "plain": "catalog:" } }),
        &[("+.rs", "")],
    );
    let refused = problems(root);
    for name in ["server", "client"] {
        let expected = format!("b/package.json: cargo.dev-dependencies: {name} uses packages");
        assert!(refused.contains(&expected), "{expected}\n---\n{refused}");
    }
    assert!(!refused.contains("plain uses packages"), "{refused}");
}

#[test]
fn a_crate_gets_what_its_platform_needs() {
    let dir = root();
    let root = dir.path();
    let here = format!("cfg(target_os = \"{}\")", std::env::consts::OS);
    let wired = |code: &str| format!("{WIRING}{code}");
    let one = "pub fn n() -> u32 {\n    1\n}\n";
    let wrong = "compile_error!(\"not for this platform\");\n";
    // window has a half for each platform, and the one for this has a part that browsers lack.
    package(
        root,
        "window",
        json!({
            "features": { "default": ["shots"], "shots": ["dep:@-/org.example.shots"] },
            "dependencies": { "@-/org.example.shots": { "optional": true } },
            "target": {
                &here: { "dependencies": { "@-/org.example.native": "workspace:*" } },
                "cfg(target_arch=\"wasm32\")": { "dependencies": { "@-/org.example.web": "workspace:*" } },
            },
        }),
        &[(
            "+.rs",
            &wired("pub fn n() -> u32 {\n    org_example_native::n()\n}\n"),
        )],
    );
    package(
        root,
        "native",
        json!({ "target": { "cfg(not(target_arch = \"wasm32\"))": { "dependencies": { "@-/org.example.disk": "workspace:*", "tool": "catalog:" } } } }),
        &[(
            "+.rs",
            &wired("pub fn n() -> u32 {\n    org_example_disk::n() + tool::N\n}\n"),
        )],
    );
    package(root, "disk", json!({}), &[("+.rs", one)]);
    let web = json!({ "dependencies": { "tool": { "workspace": true, "features": ["web"] } } });
    package(root, "web", web, &[("+.rs", wrong)]);
    package(root, "shots", json!({}), &[("+.rs", wrong)]);
    let user =
        json!({ "dependencies": { "@-/org.example.window": { "default-features": false } } });
    let code = "pub fn n() -> u32 {\n    org_example_window::n()\n}\n";
    package(root, "user", user, &[("+.rs", &wired(code))]);
    app(
        root,
        "[dependencies]\ndemo = { workspace = true, features = [\"org_example_user\"] }\n",
        "fn main() {\n    println!(\"{}\", demo::org_example_user::n());\n}\n",
    );
    write(
        root,
        "libs/tool/Cargo.toml",
        "[package]\nname = \"tool\"\nedition = \"2024\"\n[features]\nweb = []\n[lints]\n",
    );
    write(
        root,
        "libs/tool/src/lib.rs",
        "pub const N: u32 = 1 + cfg!(feature = \"web\") as u32;\n",
    );
    let manifest = read(root, "Cargo.toml") + "tool = { path = \"libs/tool\" }\n";
    write(root, "Cargo.toml", &manifest);
    generate(root);
    assert_eq!(findings(root), []);
    assert_eq!(cargo(root, &["run", "-p", "app"]), "2\n");

    let tree = |target: &str| {
        let args = [
            "tree", "-p", "app", "-e", "normal", "--prefix", "none", "--target", target,
        ];
        let shown = cargo(root, &[&args[..], &["-f", "{p} {f}"]].concat());
        let lines = shown.lines().map(|line| {
            let (name, rest) = line.split_once(' ').unwrap();
            let features = rest.rsplit_once(") ").map_or("", |(_, features)| features);
            (
                name.to_string(),
                features.trim_end_matches(" (*)").to_string(),
            )
        });
        lines.collect::<BTreeMap<String, String>>()
    };
    let web = tree("wasm32-unknown-unknown");
    assert_eq!(
        web["demo"],
        "org_example_user,org_example_web,org_example_window,org_example_window+wasm32"
    );
    assert_eq!(web["tool"], "web");
    let other = tree("x86_64-unknown-freebsd");
    assert_eq!(other["demo"], "org_example_user,org_example_window");
    assert!(!other.contains_key("tool"));

    // So does the command, with the package's default features only where they are asked for.
    let shown = view(root, &["check", "user"]);
    assert!(shown.contains("with 3 packages that it needs"), "{shown}");
    let (status, _, shown) = flatcap(root, &["cargo", "check", "window"]);
    assert_ne!(status, 0);
    assert!(shown.contains("not for this platform"), "{shown}");

    // A condition that nothing has any more takes its crate with it.
    let crates = || {
        let folders = fs::read_dir(root.join("packages/-apps")).unwrap();
        let names = folders.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<String> = names.filter(|name| !name.contains('.')).collect();
        names.sort();
        names
    };
    // Rust knows no Mac with wasm32, so nothing needs a crate for both. It knows such a Linux.
    let mut expected = vec![std::env::consts::OS, "not-wasm32", "wasm32"];
    if cfg!(target_os = "linux") {
        expected.push("linux-not-wasm32");
    }
    expected.sort();
    assert_eq!(crates(), expected);
    fs::remove_dir_all(root.join("packages/org/example/window")).unwrap();
    fs::remove_dir_all(root.join("packages/org/example/user")).unwrap();
    generate(root);
    assert_eq!(crates(), ["not-wasm32"]);
}

#[test]
fn a_test_or_binary_names_packages_through_the_crate() {
    let dir = root();
    let root = dir.path();
    package(
        root,
        "base",
        json!({}),
        &[("+.rs", "pub fn one() -> u8 {\n    1\n}\n")],
    );
    package(
        root,
        "other",
        json!({}),
        &[("+.rs", "pub fn two() -> u8 {\n    2\n}\n")],
    );
    let bin = "use org_example_a::three;\n\nfn main() {\n    println!(\"{}\", three() + org_example_base::one());\n}\n";
    let test = "mod support;\nuse org_example_a::three;\nuse support::four;\n\nmod inner {\n    #[test]\n    fn adds_up() {\n        assert_eq!(super::three() + 1, super::four());\n        assert_eq!(crate::support::four(), 4);\n    }\n}\n";
    let mut cargo_field = uses(&["base"]);
    cargo_field["bin"] = json!([{ "name": "say", "path": "_say.rs" }]);
    cargo_field["test"] = json!([{ "name": "adds-up", "path": "__tests__/adds-up.rs" }]);
    package(
        root,
        "a",
        cargo_field,
        &[
            (
                "+.rs",
                &format!("{WIRING}pub fn three() -> u8 {{\n    org_example_base::one() + 2\n}}\n"),
            ),
            ("_say.rs", bin),
            ("__tests__/adds-up.rs", test),
            (
                "__tests__/support.rs",
                "pub fn four() -> u8 {\n    org_example_a::three() + 1\n}\n",
            ),
        ],
    );
    generate(root);
    let mut found = findings(root);
    found.sort_by(|a, b| a.1.cmp(&b.1));
    let expected = [
        ("cratePackage", "a/__tests__/adds-up.rs:2"),
        ("cratePath", "a/__tests__/adds-up.rs:9"),
        ("cratePackage", "a/__tests__/support.rs:2"),
        ("cratePackage", "a/_say.rs:1"),
        ("cratePackage", "a/_say.rs:4"),
    ]
    .map(|(id, at)| (id.to_string(), at.to_string()));
    assert_eq!(found, expected);
    fix(root);
    assert_eq!(findings(root), []);
    assert!(read(root, "packages/org/example/a/__tests__/adds-up.rs")
        .contains("super::support::four(), 4"));
    assert_eq!(cargo(root, &["run"]), "4\n");
    let tests = cargo(root, &["test", "--workspace"]);
    assert!(
        tests.contains("org_example_a::adds_up::inner::adds_up ... ok"),
        "{tests}"
    );

    // What such a file uses, package.json has to list too.
    write(
        root,
        "packages/org/example/a/_say.rs",
        "fn main() {\n    demo::org_example_other::two();\n}\n",
    );
    let undeclared = ("undeclaredPackage".to_string(), "a/_say.rs:2".to_string());
    assert_eq!(findings(root), [undeclared]);
}

#[test]
fn a_package_can_export_a_macro() {
    let dir = root();
    let root = dir.path();
    let entry = "#[macro_export]\nmacro_rules! seven {\n    () => {\n        7\n    };\n}\npub use seven;\n";
    package(root, "macros", json!({}), &[("+.rs", entry)]);
    let user = format!("{WIRING}pub fn n() -> u8 {{\n    org_example_macros::seven!()\n}}\n");
    package(root, "a", uses(&["macros"]), &[("+.rs", &user)]);
    generate(root);
    assert_eq!(findings(root), []);
    cargo(root, &["check", "--workspace"]);
}

#[test]
fn an_attribute_of_the_whole_crate_is_a_setting() {
    let dir = root();
    let root = dir.path();
    let entry = "#![recursion_limit = \"256\"]\n#![allow(dead_code)]\n\nfn unused() {}\n";
    package(root, "a", json!({}), &[("+.rs", entry)]);
    let refused = problems(root);
    assert!(
        refused
            .contains("#![recursion_limit] is about the whole crate: move it to crate.attributes"),
        "{refused}"
    );
    package(root, "a", json!({}), &[("+.rs", &entry[28..])]);
    settings(root, r#","attributes":["recursion_limit = \"256\""]"#);
    generate(root);
    let library = read(root, "packages/-lib.rs");
    assert!(
        library.starts_with(
            "// Generated by flatcap. Do not edit.\n#![recursion_limit = \"256\"]\n\n"
        ),
        "{library}"
    );
    cargo(root, &["check", "--workspace"]);
}

#[test]
fn unit_tests_can_have_a_main_of_their_own() {
    let dir = root();
    let root = dir.path();
    settings(root, r#","split":"packages","testMain":"runner::main()""#);
    write(
        root,
        "runner/Cargo.toml",
        "[package]\nname = \"runner\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[lints]\nworkspace = true\n",
    );
    write(root, "runner/src/lib.rs", "pub fn main() -> std::process::ExitCode {\n    println!(\"ran by hand\");\n    std::process::ExitCode::SUCCESS\n}\n");
    let workspace =
        read(root, "Cargo.toml") + "\n[workspace.dependencies]\nrunner = { path = \"runner\" }\n";
    write(root, "Cargo.toml", &workspace);
    let runner = json!({ "dev-dependencies": { "runner": "catalog:" } });
    let tested = "#[test]\nfn is_left_out() {\n    panic!();\n}\n";
    package(root, "a", runner, &[("+.rs", tested)]);
    package(
        root,
        "b",
        json!({}),
        &[("+.rs", "#[test]\nfn has_the_harness() {}\n")],
    );
    generate(root);
    assert_eq!(findings(root), []);
    let manifest = |module: &str| read(root, &format!("packages/-crates/{module}/Cargo.toml"));
    assert!(manifest("org_example_a").contains("harness = false"));
    assert!(!manifest("org_example_b").contains("harness"));
    let own = cargo(root, &["test", "-p", "demo-package-org_example_a"]);
    assert!(own.contains("ran by hand"), "{own}");
    let with = cargo(root, &["test", "-p", "demo-package-org_example_b"]);
    assert!(with.contains("has_the_harness ... ok"), "{with}");
    // Nothing of it is in the crate that others use.
    cargo(root, &["check", "--workspace"]);
}

#[test]
fn a_package_can_be_for_other_platforms() {
    let dir = root();
    let root = dir.path();
    let other = if cfg!(windows) { "unix" } else { "windows" };
    let gated = format!("#![cfg({other})]\n\npub fn f() {{}}\n");
    let entry = format!("{WIRING}pub use org_example_a_gated as gated;\n");
    package(
        root,
        "a",
        uses(&["a.gated", "a.tests"]),
        &[("+.rs", &entry)],
    );
    package(root, "a/gated", json!({}), &[("+.rs", &gated)]);
    package(root, "a/tests", json!({}), &[("+.rs", "#![cfg(test)]\n")]);
    generate(root);
    let empty = format!("\n#[cfg(feature = \"org_example_a_gated\")]\n#[cfg(not({other}))]\npub mod org_example_a_gated {{}}\n");
    assert!(read(root, "packages/-lib.rs").contains(&empty));
    cargo(root, &["check", "--workspace", "--tests"]);
    cargo(root, &["check", "--workspace"]);
}

#[test]
fn the_crate_has_the_workspace_lints() {
    let dir = root();
    let root = dir.path();
    package(root, "a", json!({}), &[("+.rs", "")]);
    generate(root);
    // Compiling some packages turns on the libraries of all, which Cargo would report as unused.
    let cargo_lints = "\n[lints.cargo]\nunused_dependencies = \"allow\"\n";
    let both = format!("\n[lints.rust]\nunused = \"warn\"\n{cargo_lints}");
    let manifest = read(root, "packages/Cargo.toml");
    assert!(manifest.ends_with(&both), "{manifest}");
    let cargo_toml = read(root, "Cargo.toml");
    let (rest, _) = cargo_toml.split_once("\n[workspace.lints").unwrap();
    write(root, "Cargo.toml", rest);
    generate(root);
    let manifest = read(root, "packages/Cargo.toml");
    assert!(
        manifest.ends_with(cargo_lints) && !manifest.contains("[lints.rust]"),
        "{manifest}"
    );
    cargo(root, &["check", "--workspace"]);
}

#[test]
fn tests_can_turn_on_features_that_nothing_else_does() {
    let dir = root();
    let root = dir.path();
    let test =
        "#[test]\nfn sees_the_feature() {\n    assert_eq!(demo::org_example_a::port(), 1);\n}\n";
    let listing = |table: &str| {
        let mut cargo = json!({
            "features": { "test-support": [] },
            "test": [{ "name": "ports", "path": "__tests__/ports.rs" }],
        });
        cargo[table] = json!({ "@-/org.example.a": { "features": ["test-support"] } });
        let code = "#[cfg(feature = \"test-support\")]\npub fn port() -> u8 {\n    1\n}\n";
        package(
            root,
            "a",
            cargo,
            &[("+.rs", code), ("__tests__/ports.rs", test)],
        );
    };
    listing("dependencies");
    let refused = problems(root);
    assert!(
        refused.contains("cargo.dependencies lists the package itself"),
        "{refused}"
    );
    listing("dev-dependencies");
    generate(root);
    let tested = cargo(root, &["test"]);
    assert!(tested.contains("sees_the_feature ... ok"), "{tested}");
    let tested = view(root, &["test", "a"]);
    assert!(tested.contains("sees_the_feature ... ok"), "{tested}");
    // Without its tests the feature is off.
    write(
        root,
        "packages/org/example/a/+.rs",
        "#[cfg(feature = \"test-support\")]\ncompile_error!(\"on\");\n",
    );
    cargo(root, &["check"]);
}

#[test]
fn a_build_script_runs_in_the_folder_of_its_package() {
    let dir = root();
    let root = dir.path();
    let script = r#"//! Counts its runs.
#[path = "script/names.rs"]
mod names;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let folder = std::env::current_dir()?;
    assert!(folder.ends_with("packages/org/example/a"));
    assert_eq!(std::env::var_os("CARGO_MANIFEST_DIR"), Some(folder.into()));
    println!("cargo:rerun-if-changed={}", names::INPUT);
    println!("cargo::rustc-env=SAID={}", std::fs::read_to_string(names::INPUT)?.trim());
    let runs = std::fs::read_to_string("runs.txt").unwrap_or_default();
    std::fs::write("runs.txt", runs + "x")?;
    Ok(())
}
"#;
    package(
        root,
        "a",
        json!({ "bin": [{ "name": "say", "path": "_say.rs" }] }),
        &[
            ("+.rs", ""),
            (
                "_say.rs",
                "fn main() {\n    println!(\"{}\", env!(\"SAID\"));\n}\n",
            ),
            ("build.rs", script),
            (
                "script/names.rs",
                "pub const INPUT: &str = \"script/input.txt\";\n",
            ),
            ("script/input.txt", "one\n"),
        ],
    );
    assert!(problems(root).contains("build.rs must have a pub fn main"));
    let names = root.join("packages/org/example/a/script/names.rs");
    let input = fs::read_to_string(&names).unwrap();
    fs::write(&names, format!("use crate::names;\n{input}")).unwrap();
    let path = ("cratePath".to_string(), "a/script/names.rs:1".to_string());
    assert!(findings(root).contains(&path));
    fs::write(&names, input).unwrap();
    fix(root);
    let folder = root.join("packages/org/example/a");
    let fixed = fs::read_to_string(folder.join("build.rs")).unwrap();
    assert_eq!(fixed, script.replace("fn main", "pub fn main"));
    generate(root);

    let runs = || fs::read_to_string(folder.join("runs.txt")).unwrap();
    assert_eq!(cargo(root, &["run", "-p", "demo"]), "one\n");
    assert_eq!(cargo(root, &["run", "-p", "demo"]), "one\n");
    assert_eq!(runs(), "x");
    // Cargo tells by the time of the change.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    fs::write(folder.join("script/input.txt"), "two\n").unwrap();
    assert_eq!(cargo(root, &["run", "-p", "demo"]), "two\n");
    assert_eq!(runs(), "xx");

    // Without any script, the generated one has nothing to run.
    fs::remove_file(folder.join("build.rs")).unwrap();
    generate(root);
    assert!(!read(root, "packages/-build.rs").contains("Command"));

    // One that fails says why.
    write(
        &folder,
        "build.rs",
        "pub fn main() {\n    panic!(\"no such luck\");\n}\n",
    );
    generate(root);
    let output = Command::new(env!("CARGO"))
        .args(["check", "--offline"])
        .current_dir(root)
        .env("CARGO_TARGET_DIR", root.join("target"))
        .env_remove("RUSTC_WRAPPER")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no such luck"));
}

#[cfg(unix)]
#[test]
fn a_build_script_does_not_send_cargo_into_node_modules() {
    let dir = root();
    let root = dir.path();
    let files = [("+.rs", ""), ("build.rs", "pub fn main() {}\n")];
    package(root, "a", json!({}), &files);
    // As npm packages that use each other are linked.
    let folder = root.join("packages/org/example/a");
    let modules = folder.join("node_modules/@-");
    fs::create_dir_all(&modules).unwrap();
    std::os::unix::fs::symlink(&folder, modules.join("org.example.a")).unwrap();
    generate(root);
    // Cargo warns about the loop if it goes there.
    cargo(root, &["check", "-p", "demo"]);
}

#[test]
fn a_build_script_can_use_packages() {
    let dir = root();
    let root = dir.path();
    let base = "pub const NAME: &str = \"SAID\";\n";
    package(root, "base", json!({}), &[("+.rs", base)]);
    let names =
        format!("{WIRING}pub fn name() -> &'static str {{\n    org_example_base::NAME\n}}\n");
    package(root, "names", uses(&["base"]), &[("+.rs", &names)]);
    let script = "mod script {\n    pub fn name() -> &'static str {\n        org_example_names::name()\n    }\n}\n\npub fn main() {\n    println!(\"cargo::rustc-env={}=yes\", script::name());\n}\n";
    package(
        root,
        "app",
        json!({ "build-dependencies": { "@-/org.example.names": "workspace:*" } }),
        &[
            ("+.rs", "pub const SAID: &str = env!(\"SAID\");\n"),
            ("build.rs", script),
        ],
    );
    package(
        root,
        "plain",
        json!({}),
        &[("+.rs", ""), ("build.rs", "pub fn main() {}\n")],
    );
    generate(root);
    let found = ("cratePackage".to_string(), "app/build.rs:3".to_string());
    assert_eq!(findings(root), [found]);
    fix(root);
    assert!(read(root, "packages/org/example/app/build.rs")
        .contains("super::super::org_example_names::name()"));
    assert_eq!(findings(root), []);
    // The library of app does not use them.
    assert_eq!(feature(root, "org_example_app"), [""; 0]);
    cargo(root, &["check", "--workspace"]);
    view(root, &["check", "app"]);
    // Neither script is there for the others.
    view(root, &["check", "names"]);
}

#[test]
fn a_package_can_also_get_another_through_a_glob() {
    let dir = root();
    let root = dir.path();
    let wired = |rest: &str| format!("include!(\"-packages.rs\");\n{rest}");
    package(root, "gate", json!({}), &[("+.rs", "pub fn go() {}\n")]);
    let worker = wired("pub use org_example_gate as gate;\n");
    package(root, "a/worker", uses(&["gate"]), &[("+.rs", &worker)]);
    let entry =
        wired("pub use org_example_a_worker::*;\npub fn run() {\n    org_example_gate::go();\n}\n");
    package(root, "a", uses(&["a.worker", "gate"]), &[("+.rs", &entry)]);
    generate(root);
    // That fails on a warning.
    cargo(root, &["check", "--workspace"]);
}

#[test]
fn unit_tests_in_their_own_file_follow_the_same_rules() {
    let dir = root();
    let root = dir.path();
    let source = "pub fn one() -> u32 {\n    1\n}\n\n#[cfg(test)]\n#[path = \"__tests__/code.rs\"]\nmod tests;\n";
    let tests = "use super::one;\n\n#[test]\nfn is_one() {\n    assert_eq!(one(), 1);\n}\n";
    package(
        root,
        "a/b",
        json!({}),
        &[
            ("+.rs", "mod code;\npub use code::one;\n"),
            ("code.rs", source),
            ("__tests__/code.rs", tests),
        ],
    );
    generate(root);
    assert_eq!(findings(root), []);
    assert!(cargo(root, &["test", "--workspace"]).contains("code::tests::is_one ... ok"));
    let file = "packages/org/example/a/b/__tests__/code.rs";
    write(
        root,
        file,
        "use super::super::super::other;\nuse crate::x;\n",
    );
    let expected = [
        ("outsidePath", "a/b/__tests__/code.rs:1"),
        ("cratePath", "a/b/__tests__/code.rs:2"),
    ]
    .map(|(id, at)| (id.to_string(), at.to_string()));
    assert_eq!(findings(root), expected);
}

#[test]
fn files_flatcap_did_not_write_are_left_alone() {
    let dir = root();
    let root = dir.path();
    package(root, "a", json!({}), &[("+.rs", "")]);
    let mine = "[package]\nname = \"mine\"\n";
    write(root, "packages/Cargo.toml", mine);
    let (status, _, stderr) = flatcap(root, &["generate"]);
    assert_eq!(status, 1);
    assert!(
        stderr.contains("packages/Cargo.toml is in the way"),
        "{stderr}"
    );
    assert_eq!(read(root, "packages/Cargo.toml"), mine);
    assert!(!root.join("packages/-lib.rs").exists());
}

#[test]
fn the_root_manifest_needs_the_crate_and_an_edition() {
    let dir = root();
    let root = dir.path();
    package(root, "a", json!({}), &[("+.rs", "")]);
    write(root, "Cargo.toml", "[workspace]\nmembers = []\n");
    let refused = problems(root);
    assert!(
        refused.contains("[workspace].members must include \"packages\""),
        "{refused}"
    );
    assert!(
        refused.contains("[workspace.package] must set edition"),
        "{refused}"
    );
}

#[test]
fn cargo_runs_for_the_packages_it_is_given() {
    let dir = workspace();
    let root = dir.path();
    // Nothing that leaves this out may fail on it.
    package(
        root,
        "broken",
        json!({}),
        &[("+.rs", "compile_error!(\"broken\");\n")],
    );
    let example = root.join("packages/org/example");
    // The package of the folder, from any folder in it.
    let shown = view(&example.join("app/__tests__"), &["check"]);
    assert!(
        shown.contains("cargo check for @-/org.example.app, with 4 packages that it needs"),
        "{shown}"
    );
    // By name, by path and by the end of its path.
    for name in [
        "@-/org.example.frame.tick",
        "packages/org/example/frame/tick",
        "org.example.frame.tick",
        "frame.tick",
        "tick",
        "frame/tick/step.rs",
    ] {
        let folder = if name.ends_with("rs") { &example } else { root };
        let shown = view(folder, &["check", name]);
        assert!(
            shown.contains("for @-/org.example.frame.tick, with 3 packages"),
            "{name} {shown}"
        );
    }
    let shown = view(root, &["check", "util", "testing"]);
    assert!(
        shown.contains("for 2 packages, with 0 packages that one of them needs"),
        "{shown}"
    );
    // Only its own tests run.
    let shown = view(&example.join("frame/tick"), &["test"]);
    assert!(shown.contains("steps ... ok"), "{shown}");
    assert!(!shown.contains("runs ... ok"), "{shown}");
    let shown = view(root, &["test", "app"]);
    assert!(shown.contains("runs ... ok"), "{shown}");
    assert!(!shown.contains("steps ... ok"), "{shown}");
    // What Cargo and the tests get after that is the caller's.
    let shown = view(root, &["test", "app", "--", "--lib", "--", "steps"]);
    assert!(shown.contains("steps ... ok"), "{shown}");
    // A test that Cargo gets the name of is the only one too, and an option's value is no such name.
    let shown = view(root, &["test", "app", "--", "-j", "2", "steps"]);
    assert!(shown.contains("steps ... ok"), "{shown}");
    assert!(!shown.contains("runs ... ok"), "{shown}");
    let shown = view(root, &["test", "app", "--", "-j", "2"]);
    assert!(shown.contains("runs ... ok"), "{shown}");
    assert!(!shown.contains("steps ... ok"), "{shown}");

    let refuse = |args: &[&str], reason: &str| {
        let (status, _, stderr) = flatcap(root, &[&["cargo"], args].concat());
        assert_ne!(status, 0);
        assert!(stderr.contains(reason), "{reason}\n---\n{stderr}");
    };
    refuse(&["check", "nowhere"], "no Rust package is called nowhere");
    refuse(&["check", "--all"], "broken");
    refuse(&["check", "broken"], "broken");
    fs::remove_dir_all(example.join("broken")).unwrap();
    let shown = view(root, &["test", "--all"]);
    assert!(
        shown.contains("steps ... ok") && shown.contains("runs ... ok"),
        "{shown}"
    );
}

#[test]
fn all_tests_of_a_package_run_wherever_they_are() {
    let dir = root();
    let root = dir.path();
    let test = |name: &str| format!("#[test]\nfn {name}() {{}}\n");
    let entry = |name: &str| format!("#[cfg(test)]\nmod tests {{\n    {}}}\n", test(name));
    package(
        root,
        "used",
        json!({
            "bin": [{ "name": "used", "path": "_used.rs" }],
            "test": [{ "name": "own", "path": "__tests__/own.rs", "test": true }],
        }),
        &[
            ("+.rs", &entry("used_library")),
            (
                "_used.rs",
                &format!("fn main() {{}}\n{}", test("used_program")),
            ),
            ("__tests__/own.rs", &test("used_own")),
        ],
    );
    let mut cargo_field = uses(&["used"]);
    cargo_field["features"] = json!({ "more": [] });
    cargo_field["bin"] = json!([{ "name": "say", "path": "_say.rs" }]);
    cargo_field["test"] = json!([
        { "name": "first", "path": "__tests__/first.rs" },
        { "name": "second", "path": "__tests__/second.rs" },
        { "name": "own", "path": "__tests__/own.rs", "test": true },
        { "name": "more", "path": "__tests__/more.rs", "required-features": ["more"] },
    ]);
    package(
        root,
        "a",
        cargo_field,
        &[
            ("+.rs", &format!("{WIRING}{}", entry("library"))),
            ("_say.rs", &format!("fn main() {{}}\n{}", test("program"))),
            ("__tests__/first.rs", &test("shared_first")),
            ("__tests__/second.rs", &test("shared_second")),
            ("__tests__/own.rs", &test("its_own")),
            ("__tests__/more.rs", &test("with_more")),
        ],
    );
    let run = |args: &[&str]| {
        let shown = view(root, &[&["test", "a"], args].concat());
        let lines = shown
            .lines()
            .filter_map(|line| line.strip_suffix(" ... ok"));
        let names = lines.map(|line| line.rsplit([':', ' ']).next().unwrap().to_string());
        let mut names: Vec<String> = names.collect();
        names.sort();
        names
    };
    let usual = [
        "its_own",
        "library",
        "program",
        "shared_first",
        "shared_second",
    ];
    assert_eq!(run(&[]), usual);
    assert_eq!(run(&["--", "--tests", "-j", "2"]), usual);
    let more = run(&["--", "--features", "more"]);
    assert_eq!(more, [&usual[..], &["with_more"]].concat());
    // A test goes by the name that package.json gives it, whichever program it is in.
    assert_eq!(run(&["--", "--test", "first"]), ["shared_first"]);
    assert_eq!(run(&["--", "--test=own"]), ["its_own"]);
    let both = run(&[
        "--",
        "--test",
        "own",
        "--test",
        "second",
        "--",
        "--test-threads",
        "1",
    ]);
    assert_eq!(both, ["its_own", "shared_second"]);
    assert_eq!(run(&["--", "--bin", "say"]), ["program"]);
    assert_eq!(run(&["--", "--lib"]), ["library"]);
    assert_eq!(
        run(&["--", "--lib", "--test", "own"]),
        ["its_own", "library"]
    );
    assert_eq!(run(&["--", "--test", "first", "nothing"]), [""; 0]);
    let mut unknown = Command::new(env!("CARGO_BIN_EXE_flatcap"));
    unknown.args(["cargo", "test", "a", "--", "--test", "third"]);
    let output = unknown.current_dir(root).output().unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(stderr.contains("no test target named `third`"), "{stderr}");
}

#[test]
fn a_program_runs_in_the_folder_of_the_caller() {
    let dir = root();
    let root = dir.path();
    package(
        root,
        "tool",
        json!({ "bin": [{ "name": "tool", "path": "tool.rs" }] }),
        &[(
            "tool.rs",
            "fn main() {\n    println!(\"in {}\", std::env::current_dir().unwrap().display());\n}\n",
        )],
    );
    let folder = root.join("packages/org/example/tool");
    let shown = view(&folder, &["run", "tool", "--", "--quiet", "--bin", "tool"]);
    let expected = format!("in {}\n", folder.canonicalize().unwrap().display());
    assert_eq!(shown, expected);
}

#[test]
fn cargo_runs_for_the_packages_that_changed() {
    let dir = workspace();
    let root = dir.path();
    package(
        root,
        "broken",
        json!({}),
        &[("+.rs", "compile_error!(\"broken\");\n")],
    );
    write(
        root,
        ".gitignore",
        "/target\n/packages/Cargo.toml\n-*.rs\nCargo.lock\n",
    );
    let git = |args: &[&str]| {
        let set = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        let output = Command::new("git")
            .args(set)
            .args(args)
            .current_dir(root)
            .output();
        assert!(output.unwrap().status.success(), "{args:?}");
    };
    git(&["init", "-q"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "one", "--no-gpg-sign"]);
    assert!(view(root, &["check", "--changed"]).contains("no Rust package has changed"));

    write(
        root,
        "packages/org/example/util/+.rs",
        "pub fn double(n: u32) -> u32 {\n    n + n\n}\n",
    );
    package(root, "new", json!({}), &[("+.rs", "")]);
    let shown = view(root, &["check", "--changed"]);
    assert!(
        shown.contains("cargo check for 2 packages, with 0 packages"),
        "{shown}"
    );
    git(&["add", "."]);
    git(&["commit", "-qm", "two", "--no-gpg-sign"]);
    assert!(view(root, &["check", "--changed"]).contains("no Rust package has changed"));
    let shown = view(root, &["check", "--changed=HEAD~1"]);
    assert!(shown.contains("cargo check for 2 packages"), "{shown}");
}

#[test]
fn a_view_builds_libraries_as_the_whole_does() {
    let dir = root();
    let root = dir.path();
    // Two packages want different features of one library.
    write(
        root,
        "libs/tool/Cargo.toml",
        "[package]\nname = \"tool\"\nedition = \"2024\"\n[features]\nx = []\ny = []\n[lints]\n",
    );
    write(
        root,
        "libs/tool/src/lib.rs",
        "pub const BOTH: bool = cfg!(feature = \"x\") && cfg!(feature = \"y\");\n",
    );
    let manifest =
        read(root, "Cargo.toml") + "\n[workspace.dependencies]\ntool = { path = \"libs/tool\" }\n";
    write(root, "Cargo.toml", &manifest);
    let with = |feature: &str| json!({ "dependencies": { "tool": { "workspace": true, "features": [feature] } } });
    package(
        root,
        "a",
        with("x"),
        &[("+.rs", "const _: () = assert!(tool::BOTH);\n")],
    );
    package(
        root,
        "b",
        with("y"),
        &[("+.rs", "const _: () = assert!(tool::BOTH);\n")],
    );
    generate(root);
    cargo(root, &["check"]);
    let shown = view(root, &["check", "a"]);
    assert!(
        shown.contains("Compiling demo") && !shown.contains("Checking tool"),
        "{shown}"
    );
}

#[test]
fn a_package_may_not_depend_on_which_crate_it_is_in() {
    let dir = root();
    let root = dir.path();
    package(
        root,
        "a",
        json!({ "dependencies": { "bytes": "1" } }),
        &[
            (
                "+.rs",
                &format!("{WIRING}mod secret;\npub use secret::Shown;\n"),
            ),
            ("secret.rs", "pub struct Shown;\n"),
        ],
    );
    package(root, "a/sibling", json!({}), &[("+.rs", "")]);
    let source = r#"use super::org_example_a::Shown;
use super::super::anything;
use crate::Shown as Other;
use super::org_example_a_sibling;
use org_example_a::Shown as Third;
use bytes::Bytes;
pub(crate) struct Mine;
impl Shown { pub fn extra(&self) {} }
impl std::fmt::Display for Shown {}
impl From<Mine> for Shown {}
impl Clone for Mine {}
impl super::org_example_a::Marker for Vec<Mine> {}
const NAME: &str = env!("CARGO_PKG_NAME");
/// crate::fine in a comment, and "crate::fine" in text.
#[serde(with = "crate::codec")]
struct S(&'static str);
macro_rules! m { () => { $crate::x(); crate::y() } }
mod tests { use super::super::org_example_a::Shown; use super::Mine; }
"#;
    package(
        root,
        "a/b",
        json!({ "dependencies": { "@-/org.example.a": "workspace:*" } }),
        &[
            (
                "+.rs",
                &format!("{WIRING}mod code;\npub(super) use code::S;\n"),
            ),
            ("code.rs", source),
        ],
    );
    generate(root);
    let mut found = findings(root);
    found.sort_by_key(|(_, at)| {
        let (file, line) = at.rsplit_once(':').unwrap();
        (file.to_string(), line.parse::<usize>().unwrap())
    });
    let expected = [
        ("outsideVisibility", "a/b/+.rs:4"),
        ("outsidePath", "a/b/code.rs:2"),
        ("cratePath", "a/b/code.rs:3"),
        ("undeclaredPackage", "a/b/code.rs:4"),
        ("cratePackage", "a/b/code.rs:5"),
        ("undeclaredCrate", "a/b/code.rs:6"),
        ("crateVisibility", "a/b/code.rs:7"),
        ("foreignImpl", "a/b/code.rs:8"),
        ("foreignImpl", "a/b/code.rs:9"),
        ("foreignImpl", "a/b/code.rs:12"),
        ("crateVariable", "a/b/code.rs:13"),
        ("cratePath", "a/b/code.rs:15"),
        ("cratePath", "a/b/code.rs:17"),
    ]
    .map(|(id, at)| (id.to_string(), at.to_string()));
    assert_eq!(found, expected);
}

#[test]
fn a_module_named_like_an_outside_crate_is_not_that_crate() {
    let dir = root();
    let root = dir.path();
    let listed = json!({ "dependencies": { "bytes": "1" } });
    package(root, "a", listed, &[("+.rs", "")]);
    let entry = "mod bytes;\nmod code;\nmod other;\n";
    let uses = |import: &str| format!("{import}\npub fn n() -> usize {{ bytes::count() }}\n");
    package(
        root,
        "b",
        json!({}),
        &[
            ("+.rs", entry),
            ("bytes.rs", "pub fn count() -> usize { 1 }\n"),
            ("code.rs", &uses("use super::*;")),
            ("other.rs", &uses("")),
        ],
    );
    generate(root);
    let expected = [("undeclaredCrate".to_string(), "b/other.rs:2".to_string())];
    assert_eq!(findings(root), expected);
}

#[test]
fn the_folder_of_the_manifest_is_never_the_package() {
    let dir = root();
    let root = dir.path();
    let code = r#"pub const HERE: &str = env!("CARGO_MANIFEST_DIR");
pub const TEXT: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/text.txt"));
pub const NAME: &str = env!("CARGO_PKG_NAME");
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
#[test]
fn it_finds_the_package() {
    let text = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("text.txt");
    assert_eq!(std::fs::read_to_string(text).unwrap(), TEXT);
    assert_eq!(std::fs::read_to_string(format!("{HERE}/text.txt")).unwrap(), TEXT);
    assert!(NAME == "demo" && VERSION == "0.0.0");
}
"#;
    let script = "pub fn main() {\n    let _ = std::env::var_os(\"CARGO_MANIFEST_DIR\");\n    include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/text.txt\"));\n}\n";
    let template = "macro_rules! here {\n    () => {\n        env!(\"CARGO_MANIFEST_DIR\")\n    };\n}\npub(super) use here;\n";
    package(
        root,
        "a",
        json!({ "test": [{ "name": "t", "path": "__tests__/t.rs" }] }),
        &[
            ("+.rs", "pub mod code;\n"),
            ("code.rs", code),
            ("text.txt", "a"),
            ("build.rs", script),
            ("__tests__/t.rs", "mod support;\n"),
            ("__tests__/support.rs", code),
        ],
    );
    let inner = format!("mod template;\n{code}");
    package(
        root,
        "b",
        json!({}),
        &[
            ("+.rs", &inner),
            ("text.txt", "b"),
            ("template.rs", template),
        ],
    );
    package(root, "b/c", json!({}), &[("+.rs", code), ("text.txt", "c")]);
    generate(root);
    let reported = || {
        let mut found = findings(root);
        found.sort_by(|a, b| a.1.cmp(&b.1));
        assert!(
            found.iter().all(|(id, _)| id == "crateVariable"),
            "{found:?}"
        );
        found.into_iter().map(|(_, at)| at).collect::<Vec<_>>()
    };
    let expected = [
        "a/__tests__/support.rs:1",
        "a/__tests__/support.rs:2",
        "a/__tests__/support.rs:3",
        "a/__tests__/support.rs:7",
        "a/build.rs:3",
        "a/code.rs:1",
        "a/code.rs:2",
        "a/code.rs:3",
        "a/code.rs:7",
        "b/+.rs:2",
        "b/+.rs:3",
        "b/+.rs:4",
        "b/+.rs:8",
        "b/c/+.rs:1",
        "b/c/+.rs:2",
        "b/c/+.rs:3",
        "b/c/+.rs:7",
        "b/template.rs:3",
    ];
    assert_eq!(reported(), expected);

    fix(root);
    generate(root);
    let names = ["a/__tests__/support.rs:3", "a/code.rs:3", "b/+.rs:4"];
    assert_eq!(
        reported(),
        [&names[..], &["b/c/+.rs:3", "b/template.rs:3"]].concat()
    );
    let read =
        |path: &str| fs::read_to_string(root.join("packages/org/example").join(path)).unwrap();
    let fixed = code
        .replacen(
            r#"env!("CARGO_MANIFEST_DIR")"#,
            r#"concat!(env!("CARGO_MANIFEST_DIR"), "/org/example/b/c")"#,
            1,
        )
        .replace("\"/text.txt\"", "\"/org/example/b/c/text.txt\"")
        .replace(
            r#"Path::new(env!("CARGO_MANIFEST_DIR"))"#,
            r#"Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/org/example/b/c"))"#,
        );
    assert_eq!(read("b/c/+.rs"), fixed);
    // The macro is there only to be left alone.
    write(&root.join("packages/org/example/b"), "template.rs", "");
    cargo(root, &["test", "--workspace"]);

    // Such a path does not follow a package that moves.
    let packages = root.join("packages/org/example");
    fs::rename(packages.join("b/c"), packages.join("b/d")).unwrap();
    let manifest = fs::read_to_string(packages.join("b/d/package.json")).unwrap();
    let manifest = manifest.replace("org.example.b.c", "org.example.b.d");
    write(&packages.join("b/d"), "package.json", &manifest);
    generate(root);
    assert_eq!(
        reported(),
        [
            &names[..],
            &["b/d/+.rs:1", "b/d/+.rs:2", "b/d/+.rs:3", "b/d/+.rs:7"]
        ]
        .concat()
    );
}

#[test]
fn nothing_changes_without_the_setting() {
    let dir = workspace();
    let root = dir.path();
    write(
        root,
        "package.json",
        r#"{"private":true,"type":"module","workspaces":["packages/**"]}"#,
    );
    let (status, _, stderr) = flatcap(root, &["generate"]);
    assert_eq!(status, 2);
    assert!(stderr.contains("set crate"), "{stderr}");
    assert_eq!(findings(root), []);
}

/// Code as it is before a workspace sets `crate`, when every package is a crate.
fn unmigrated() -> tempfile::TempDir {
    let dir = root();
    let root = dir.path();
    package(
        root,
        "a/base",
        json!({}),
        &[
            (
                "+.rs",
                "pub mod codec;\npub mod shapes;\npub fn one() -> u8 {\n    1\n}\n",
            ),
            ("codec.rs", "pub fn two() -> u8 {\n    2\n}\n"),
            (
                "shapes.rs",
                "#[derive(Clone, Copy)]\npub struct Dot(pub u8);\npub trait Size {\n    fn size(&self) -> u8;\n}\n",
            ),
        ],
    );
    let entry = r#"//! What this package is for.
#![allow(clippy::all)]

// Everything about the window.
#[path = "sub/window_impl.rs"]
pub mod window;
pub mod deep;
pub(crate) mod hidden;
pub use org_example_a_base as base;
pub use org_example_a_base::codec as codec;
use org_example_a_base as short;
pub mod again {
    pub use org_example_a_base as more;
}

pub(crate) struct Inner {
    pub(crate) value: u8,
}

pub(crate) fn make() -> Inner {
    Inner { value: ::org_example_a_base::one() + short::one() }
}

thread_local! {
    pub(crate) static SEEN: u8 = org_example_a_base::one();
}

mod inline {
    use crate::Inner;
    pub(crate) fn read(inner: &Inner) -> u8 {
        inner.value + org_example_a_base::codec::two()
    }
}

pub fn total() -> u8 {
    inline::read(&make()) + window::area() + deep::er::depth() + hidden::three() + SEEN.with(|seen| *seen) + deep::er::shared!() + base::one() + again::more::one()
}
"#;
    // Its folder says it is two modules deep, and #[path] that it is one.
    let window = r#"use crate::{hidden, make};
use org_example_a_base::{shapes::{Dot, Size}, codec};

pub(crate) struct Wide(pub(crate) Dot);

impl org_example_a_base::shapes::Size for Wide {
    fn size(&self) -> u8 {
        let all = vec![org_example_a_base::one(), crate::make().value, self.0.0];
        assert!(matches!(all.len(), 3), "{}", ::org_example_a_base::one());
        all.iter().sum()
    }
}

pub fn area() -> u8 {
    let _ = <Wide as org_example_a_base::shapes::Size>::size;
    Wide(Dot(codec::two())).size() + make().value + hidden::three()
}

#[cfg(test)]
#[path = "../__tests__/window.rs"]
mod tests;
"#;
    let tests = r#"#[path = "window/more.rs"]
mod more;
use super::area;
use crate::hidden::three;

#[test]
fn it_adds_up() {
    assert_eq!(three(), 3);
    assert_eq!(org_example_a_base::one(), 1);
    assert_eq!(area(), 10);
    assert_eq!(crate::total(), 30);
}
"#;
    let deeper = r#"pub(in crate::deep) const HERE: u8 = 1;
pub(crate) use org_example_a_base::one as first;

macro_rules! shared {
    () => {
        1
    };
}
pub(crate) use shared;

pub fn depth() -> u8 {
    HERE + first() + super::super::hidden::three() + crate::hidden::three() + org_example_a_base::one()
}

#[allow(unused_macros)]
macro_rules! by_hand {
    () => {
        crate::hidden::three()
    };
}
"#;
    package(
        root,
        "a",
        uses(&["a.base"]),
        &[
            ("+.rs", entry),
            ("sub/window_impl.rs", window),
            ("__tests__/window.rs", tests),
            ("__tests__/window/more.rs", "#[test]\nfn it_reaches_down() {\n    assert_eq!(crate::hidden::three() + org_example_a_base::one(), 4);\n}\n"),
            ("deep.rs", "pub mod er;\n"),
            ("deep/er.rs", deeper),
            ("hidden.rs", "pub(crate) fn three() -> u8 {\n    3\n}\n"),
        ],
    );
    dir
}

fn fix(root: &Path) -> (i32, String, String) {
    flatcap(
        root,
        &[
            "check",
            "--fix",
            "--rule",
            "rust-packages",
            "--rule",
            "movable-rust-packages",
        ],
    )
}

#[test]
fn fix_rewrites_what_counts_on_the_crate_and_changes_nothing_else() {
    let dir = unmigrated();
    let root = dir.path();
    // The code compiles as it was written, one crate for each package.
    for (name, deps) in [
        ("a/base", ""),
        (
            "a",
            "org-example-a-base = { path = \"base\" }\n[workspace]\n",
        ),
    ] {
        let crate_name = format!("org-example-{}", name.replace('/', "-"));
        write(
            root,
            &format!("packages/org/example/{name}/Cargo.toml"),
            &format!("[package]\nname = \"{crate_name}\"\nedition = \"2024\"\n[lib]\npath = \"+.rs\"\n[dependencies]\n{deps}"),
        );
    }
    let before = root.join("packages/org/example/a");
    cargo(&before, &["test", "--quiet"]);
    for name in ["a/base", "a"] {
        let folder = root.join("packages/org/example").join(name);
        fs::remove_file(folder.join("Cargo.toml")).unwrap();
        let _ = fs::remove_file(folder.join("Cargo.lock"));
        let _ = fs::remove_dir_all(folder.join("target"));
    }

    let shown = flatcap(root, &["check", "--rule", "movable-rust-packages"]).2;
    assert!(shown.contains("; --fix settles "), "{shown}");
    let (_, left, told) = fix(root);
    assert!(told.contains("flatcap: made "), "{told}");
    generate(root);
    assert!(root.join("packages/-lib.rs").exists(), "{left}");
    cargo(root, &["test", "--workspace"]);

    let read = |file: &str| fs::read_to_string(before.join(file)).unwrap();
    let entry = read("+.rs");
    assert!(
        entry.starts_with("//! What this package is for.\n#![allow(clippy::all)]\n\ninclude!(\"-packages.rs\");\n\n// Everything about the window.\n#[path = "),
        "{entry}"
    );
    for line in [
        "\nmod hidden;\npub use org_example_a_base as base;\npub use org_example_a_base::codec as codec;\nuse org_example_a_base as short;\npub mod again {\n    pub use super::org_example_a_base as more;\n}\n",
        "\nstruct Inner {\n    value: u8,\n}\n\nfn make() -> Inner {\n    Inner { value: org_example_a_base::one() + short::one() }",
        "\n    static SEEN: u8 = org_example_a_base::one();",
        "\n    use super::Inner;\n    pub(super) fn read(inner: &Inner) -> u8 {\n        inner.value + super::org_example_a_base::codec::two()",
    ] {
        assert!(entry.contains(line), "{line}\n---\n{entry}");
    }
    let window = read("sub/window_impl.rs");
    for line in [
        "use super::{hidden, make};\nuse super::org_example_a_base::{shapes::{Dot, Size}, codec};\n\npub(super) struct Wide(pub(super) Dot);\n\nimpl super::org_example_a_base::shapes::Size for Wide {",
        "vec![super::org_example_a_base::one(), super::make().value, self.0.0]",
        "\"{}\", super::org_example_a_base::one())",
        "<Wide as super::org_example_a_base::shapes::Size>::size",
    ] {
        assert!(window.contains(line), "{line}\n---\n{window}");
    }
    let deeper = read("deep/er.rs");
    for line in [
        "pub(in super::super::deep) const HERE: u8 = 1;\npub(in super::super) use super::super::org_example_a_base::one as first;\n",
        "+ super::super::hidden::three() + super::super::hidden::three() + super::super::org_example_a_base::one()",
        "}\npub(in super::super) use shared;\n",
        "    () => {\n        crate::hidden::three()\n    };\n",
    ] {
        assert!(deeper.contains(line), "{line}\n---\n{deeper}");
    }

    // Only what a person has to decide is left, and a second time there is nothing to do.
    let after = sources(root);
    assert_eq!(
        findings(root),
        [("cratePath".to_string(), "a/deep/er.rs:18".to_string())]
    );
    assert!(fix(root).2.contains("made 0 edits in 0 files"));
    assert_eq!(sources(root), after);
}

#[test]
fn fix_drops_what_the_wiring_brings_in() {
    let dir = root();
    let root = dir.path();
    let base = "pub fn one() -> u8 {\n    1\n}\npub fn two() -> u8 {\n    2\n}\n";
    let sum = "pub fn sum() -> u8 {\n    org_example_a_base::one() + two()\n}\n";
    package(root, "a/base", json!({}), &[("+.rs", base)]);
    let cases = [
        (
            "first",
            "use org_example_a_base::{self, two};\n",
            "use org_example_a_base::{two};\n",
        ),
        (
            "last",
            "use org_example_a_base::{two, self};\n",
            "use org_example_a_base::{two};\n",
        ),
        (
            "whole",
            "use org_example_a_base;\nuse org_example_a_base::two;\n",
            "use org_example_a_base::two;\n",
        ),
    ];
    for (name, before, _) in cases {
        package(
            root,
            &format!("a/{name}"),
            uses(&["a.base"]),
            &[("+.rs", &format!("{before}{sum}"))],
        );
    }
    let (code, left, _) = fix(root);
    generate(root);
    for (name, _, after) in cases {
        let file = root.join(format!("packages/org/example/a/{name}/+.rs"));
        let text = fs::read_to_string(file).unwrap();
        assert_eq!(
            text,
            format!("include!(\"-packages.rs\");\n\n{after}{sum}"),
            "{code} {left}"
        );
    }
    cargo(root, &["check", "--workspace"]);

    // What others may use under that name is for a person to decide.
    let shown = "include!(\"-packages.rs\");\npub use org_example_a_base::{self, two};\n";
    write(&root.join("packages/org/example/a/first"), "+.rs", shown);
    fix(root);
    let file = root.join("packages/org/example/a/first/+.rs");
    assert_eq!(fs::read_to_string(file).unwrap(), shown);
    let found = ("repeatedPackage".to_string(), "a/first/+.rs:2".to_string());
    assert!(findings(root).contains(&found));
}

#[test]
fn fix_leaves_code_whose_module_is_not_certain() {
    let dir = root();
    let root = dir.path();
    package(root, "a/base", json!({}), &[("+.rs", "pub fn one() {}\n")]);
    let code = "use crate::here;\npub fn f() {\n    here();\n    org_example_a_base::one();\n}\n";
    let shown = "pub use org_example_a_base as all;\n";
    let made = format!("// Generated by a script. Do not edit.\n{code}");
    package(
        root,
        "a",
        uses(&["a.base"]),
        &[
            (
                "+.rs",
                "pub fn here() {}\n#[path = \"twice.rs\"]\npub mod first;\npub mod below {\n    pub fn here() {}\n    #[path = \"../twice.rs\"]\n    pub mod second;\n}\npub mod sure;\npub mod shown;\n#[path = \"generated/table.rs\"]\npub mod table;\n",
            ),
            ("twice.rs", code),
            ("nowhere.rs", code),
            ("shown.rs", shown),
            ("generated/table.rs", &made),
            ("sure.rs", &format!("{code}#[serde(with = \"crate::codec\", default = \"org_example_a_base::one\")]\nstruct S;\n")),
        ],
    );
    package(
        root,
        "b",
        json!({ "dependencies": { "@-/org.example.a.base": "workspace:*" }, "test": [{ "name": "t", "path": "__tests__/t.rs" }] }),
        &[
            ("+.rs", ""),
            (
                "__tests__/t.rs",
                "#[path = \"../../a/tested.rs\"]\nmod tested;\n",
            ),
        ],
    );
    write(root, "packages/org/example/a/tested.rs", code);
    fix(root);
    let read =
        |file: &str| fs::read_to_string(root.join("packages/org/example/a").join(file)).unwrap();
    for file in ["twice.rs", "nowhere.rs"] {
        assert_eq!(read(file), code, "{file}");
    }
    // Only the test of b compiles this one.
    let tested = read("tested.rs");
    assert!(tested.starts_with("use super::here;\n"), "{tested}");
    assert!(
        tested.contains("    demo::org_example_a_base::one();"),
        "{tested}"
    );
    assert_eq!(read("shown.rs"), shown);
    assert_eq!(read("generated/table.rs"), made);
    let sure = read("sure.rs");
    assert!(sure.starts_with("use super::here;\n"), "{sure}");
    assert!(
        sure.contains(r#"with = "super::codec", default = "super::org_example_a_base::one")"#),
        "{sure}"
    );
    let reported = findings(root);
    let whole = ("packageReexport".to_string(), "a/shown.rs:1".to_string());
    assert!(reported.contains(&whole), "{reported:?}");
    let table = (
        "cratePath".to_string(),
        "a/generated/table.rs:2".to_string(),
    );
    assert!(reported.contains(&table), "{reported:?}");
    for file in ["twice.rs", "nowhere.rs"] {
        for line in [1, 4] {
            let at = format!("a/{file}:{line}");
            assert!(
                reported.iter().any(|(_, found)| *found == at),
                "{at} {reported:?}"
            );
        }
    }
}

#[test]
fn fix_stays_in_the_paths_it_is_given() {
    let dir = unmigrated();
    let root = dir.path();
    let before = sources(root);
    let file = "packages/org/example/a/hidden.rs";
    let folder = "packages/org/example/a/deep";
    let args = ["check", "--fix", "--rule", "movable-rust-packages"];
    flatcap(
        root,
        &[&args[..], &[folder, "--ignore-pattern", "er.rs"]].concat(),
    );
    assert_eq!(sources(root), before);
    flatcap(root, &[&args[..], &[folder]].concat());
    let changed: Vec<PathBuf> = sources(root)
        .into_iter()
        .filter(|(path, text)| before.get(path) != Some(text))
        .map(|(path, _)| path)
        .collect();
    assert_eq!(changed.len(), 1, "{changed:?}");
    assert!(changed[0].ends_with("deep/er.rs"));
    assert!(fs::read_to_string(root.join(file))
        .unwrap()
        .contains("pub(crate)"));
}

#[test]
fn the_generated_code_is_as_rustfmt_writes_it() {
    let dir = root();
    let root = dir.path();
    let names = [
        "bundles",
        "migrations.of-the-settings-store",
        "records.of-the-settings-store",
    ];
    let system = |name: &str| format!("target_os = \"{name}\"");
    let gate = format!(
        "#![cfg(any(\n    {},\n    {},\n    all({}, {})\n))]\n",
        system("android"),
        system("macos"),
        system("linux"),
        "target_pointer_width = \"64\""
    );
    package(root, names[0], json!({}), &[("+.rs", "pub fn all() {}\n")]);
    for name in &names[1..] {
        let cargo = json!({ "build-dependencies": { "@-/org.example.bundles": "workspace:*" } });
        let folder = name.replace('.', "/");
        let files = [("+.rs", gate.as_str()), ("build.rs", "pub fn main() {}\n")];
        package(root, &folder, cargo, &files);
    }
    generate(root);
    let library = read(root, "packages/-lib.rs");
    assert!(
        library.contains("#[cfg(not(any(\n    target_os = "),
        "{library}"
    );
    let script = read(root, "packages/-build.rs");
    assert!(script.contains("#[cfg(any(\n    feature = "), "{script}");
    let files = ["packages/-lib.rs", "packages/-build.rs"].map(|file| root.join(file));
    let output = Command::new("rustfmt")
        .args(["--check", "--edition", "2024"])
        .args(files)
        .output()
        .unwrap();
    let changes = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{changes}");
}

fn passed(shown: &str) -> Vec<&str> {
    let lines = shown.lines();
    let mut names: Vec<&str> = lines
        .filter_map(|line| line.strip_prefix("test ")?.strip_suffix(" ... ok"))
        .collect();
    names.sort_unstable();
    names
}

/// The program of `cargo knife`, which Cargo installs once.
fn knife() -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("cargo-knife-0.1.0");
    let program = folder.join("bin/cargo-knife");
    if !program.exists() {
        let mut cargo = Command::new(env!("CARGO"));
        cargo.args([
            "install",
            "--quiet",
            "--locked",
            "cargo-knife@0.1.0",
            "--root",
        ]);
        assert!(cargo.arg(folder).status().unwrap().success());
    }
    program
}

#[test]
fn cargo_knife_compiles_the_crate_in_slices() {
    let dir = workspace();
    let root = dir.path();
    // It has a script, and tests that use what uses it.
    let mut maker = json!({ "dev-dependencies": { "@-/org.example.frame": "workspace:*" } });
    maker["build-dependencies"] = json!({ "@-/org.example.util": "workspace:*" });
    let code = "pub const MADE: &str = env!(\"MADE\");\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn made() {\n        super::super::org_example_frame::Session::start();\n        assert_eq!(super::MADE, \"4\");\n        assert!(module_path!().starts_with(\"demo::org_example_util_made::\"));\n    }\n}\n";
    let script = "pub fn main() {\n    let made = super::org_example_util::double(2);\n    println!(\"cargo::rustc-env=MADE={made}\");\n}\n";
    let entry = format!("{WIRING}mod code;\npub use code::MADE;\n");
    let files = [
        ("+.rs", entry.as_str()),
        ("code.rs", code),
        ("build.rs", script),
    ];
    package(root, "util/made", maker, &files);
    let session = "use super::{org_example_frame__menu::Route, org_example_util_made::MADE};\n\npub struct Session(pub u32);\n\nimpl Session {\n    pub fn start() -> Self {\n        let _ = MADE;\n        Self(Route::Home as u32 + 1)\n    }\n}\n";
    let entry = format!("{WIRING}mod session;\npub use session::Session;\n");
    let files = [("+.rs", entry.as_str()), ("session.rs", session)];
    let mut frame = uses(&["frame._menu", "util.made"]);
    frame["features"] = json!({ "fast": [] });
    package(root, "frame", frame, &files);
    generate(root);
    let manifest = read(root, "packages/Cargo.toml");
    let line = "org_example_util_made = [\"org_example_frame\"]\n";
    assert!(manifest.contains(line), "{manifest}");

    let whole = cargo(root, &["test", "--workspace"]);
    let output = Command::new(knife())
        .args(["knife", "--slices", "9", "test", "--workspace", "--offline"])
        .current_dir(root)
        .env("CARGO", env!("CARGO"))
        .env("CARGO_TARGET_DIR", root.join("target/knife"))
        .env_remove("RUSTC_WRAPPER")
        .output()
        .unwrap();
    let said = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{said}");
    assert!(!said.contains("warning"), "{said}");
    assert!(said.contains("cargo-knife: compiled demo"), "{said}");
    let tests = String::from_utf8(output.stdout).unwrap();
    assert_eq!(passed(&tests), passed(&whole));
    assert_eq!(passed(&whole).len(), 3, "{whole}");
    // Neither the files of the workspace nor what Cargo knows about it change.
    assert_eq!(flatcap(root, &["generate", "--check"]).0, 0);
}

const PACKAGES: &str = r#","split":"packages""#;
const SLICES: &str = r#","split":{"slices":3}"#;

/// The crates of the workspace that Cargo compiled, without the prefix that they share.
fn compiled(root: &Path, args: &[&str]) -> Vec<String> {
    let output = Command::new(env!("CARGO"))
        .args(args)
        .current_dir(root)
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_TARGET_DIR", root.join("target"))
        .env_remove("RUSTC_WRAPPER")
        .output()
        .unwrap();
    let said = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{said}");
    assert!(!said.contains("warning"), "{said}");
    let lines = said.lines().map(str::trim);
    let lines = lines.filter_map(|line| {
        let name = line
            .strip_prefix("Compiling ")
            .or(line.strip_prefix("Checking "))?;
        Some(
            name.split(' ')
                .next()?
                .replace("demo-package-org_example_", ""),
        )
    });
    let mut names: Vec<String> = lines.collect();
    names.sort();
    names
}

/// A library from outside the packages, in the catalog.
fn outside(root: &Path) {
    let manifest =
        read(root, "Cargo.toml") + "\n[workspace.dependencies]\noutside = { path = \"outside\" }\n";
    write(root, "Cargo.toml", &manifest);
    let outside = "[package]\nname = \"outside\"\nedition = \"2024\"\n\n[features]\nmore = []\n\n[lints]\nworkspace = true\n";
    write(root, "outside/Cargo.toml", outside);
    write(
        root,
        "outside/src/lib.rs",
        "pub const MORE: bool = cfg!(feature = \"more\");\n",
    );
}

/// A workspace with what a crate of its own could get wrong: a script that uses a package, tests that use what uses
/// them, a library, features of several packages, a package without a library and one for another platform.
fn varied() -> tempfile::TempDir {
    let dir = workspace();
    let root = dir.path();
    outside(root);
    let mut maker = json!({ "dev-dependencies": { "@-/org.example.user": "workspace:*" } });
    maker["build-dependencies"] = json!({ "@-/org.example.util": "workspace:*" });
    let code = "pub const MADE: &str = env!(\"MADE\");\n\n/// ```\n/// assert_eq!(demo::org_example_made::one(), 1);\n/// ```\npub fn one() -> u8 {\n    1\n}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn made() {\n        let made: &str = super::super::org_example_user::MADE;\n        assert_eq!(made, \"4\");\n        assert!(module_path!().starts_with(\"demo::org_example_made::\"));\n    }\n}\n";
    let script = "pub fn main() {\n    let made = super::org_example_util::double(2);\n    println!(\"cargo::rustc-env=MADE={made}\");\n}\n";
    package(
        root,
        "made",
        maker,
        &[
            (
                "+.rs",
                &format!("{WIRING}mod code;\npub use code::{{MADE, one}};\n"),
            ),
            ("code.rs", code),
            ("build.rs", script),
        ],
    );
    let mut user = uses(&["made", "elsewhere", "sharing"]);
    user["dependencies"]["outside"] = json!({ "workspace": true, "optional": true });
    user["features"] = json!({ "loud": ["dep:outside", "outside?/more", "shared"], "shared": [] });
    user["bin"] = json!([{ "name": "user", "path": "_user.rs" }]);
    let code = "pub use super::org_example_made::MADE;\n\n#[cfg(feature = \"loud\")]\npub const LOUD: bool = outside::MORE;\n#[cfg(not(feature = \"loud\"))]\npub const LOUD: bool = false;\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn quiet() {\n        assert_eq!(super::LOUD, cfg!(feature = \"shared\"));\n    }\n}\n";
    let program = "fn main() {\n    use demo::org_example_user::{LOUD, MADE};\n    println!(\"{MADE} {LOUD} {}\", demo::org_example_sharing::SHARED);\n}\n";
    package(
        root,
        "user",
        user,
        &[
            (
                "+.rs",
                &format!("{WIRING}mod code;\npub use code::{{LOUD, MADE}};\n"),
            ),
            ("code.rs", code),
            ("_user.rs", program),
        ],
    );
    let code = "pub const SHARED: bool = cfg!(feature = \"shared\");\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn shares() {\n        let _ = outside::MORE;\n        assert_eq!(super::SHARED, cfg!(feature = \"loud\"));\n    }\n}\n";
    let files = [
        ("+.rs", "mod code;\npub use code::SHARED;\n"),
        ("code.rs", code),
    ];
    package(
        root,
        "sharing",
        json!({
            "features": { "shared": [], "loud": [] },
            "dev-dependencies": { "outside": "catalog:" },
        }),
        &files,
    );
    let gone = "#![cfg(target_os = \"none\")]\npub const GONE: u8 = 0;\n";
    package(root, "elsewhere", json!({}), &[("+.rs", gone)]);
    let program = json!({ "bin": [{ "name": "alone", "path": "_alone.rs" }] });
    let files = [("_alone.rs", "fn main() {\n    println!(\"alone\");\n}\n")];
    package(root, "alone", program, &files);
    dir
}

#[test]
fn the_same_code_compiles_as_one_crate_as_slices_and_as_a_crate_for_each_package() {
    let mut expected: Option<Vec<String>> = None;
    let mut crates = Vec::new();
    for split in ["", r#","split":"none""#, SLICES, PACKAGES] {
        let dir = varied();
        let root = dir.path();
        settings(root, split);
        let before = sources(root);
        generate(root);
        assert_eq!(flatcap(root, &["generate", "--check"]).0, 0);
        assert_eq!(findings(root), []);
        assert_eq!(sources(root), before);

        let test = ["test", "--workspace"];
        let shown = cargo(root, &test);
        let names: Vec<String> = passed(&shown)
            .into_iter()
            .map(|name| {
                // A doc test's name has the path of its file.
                let at = name.find("org/example").unwrap_or(0);
                name[at..].to_string()
            })
            .collect();
        assert_eq!(names.len(), 6, "{split} {shown}");
        assert_eq!(
            expected.get_or_insert_with(|| names.clone()),
            &names,
            "{split}"
        );
        // Nothing has changed, so nothing is compiled.
        assert_eq!(compiled(root, &test), [""; 0], "{split}");
        generate(root);
        assert_eq!(compiled(root, &test), [""; 0], "{split}");

        // Features reach the packages wherever they are.
        assert_eq!(
            cargo(root, &["run", "-p", "demo", "--bin", "user"]),
            "4 false false\n"
        );
        let loud = ["run", "-p", "demo", "--features", "loud", "--bin", "user"];
        assert_eq!(cargo(root, &loud), "4 true true\n");
        cargo(root, &["test", "--workspace", "--features", "loud"]);
        assert_eq!(
            cargo(root, &["run", "-p", "demo", "--bin", "alone"]),
            "alone\n"
        );
        for name in ["util", "made", "user", "frame.tick", "app"] {
            view(root, &["test", name]);
            view(root, &["clippy", name]);
        }
        let shown = view(root, &["test", "frame.tick"]);
        assert_eq!(
            passed(&shown),
            ["org_example_frame_tick::step::tests::steps"]
        );

        let parts = fs::read_dir(root.join("packages/-crates"));
        let parts = parts.into_iter().flatten().flatten();
        let libraries: Vec<PathBuf> = parts.map(|part| part.path().join("-lib.rs")).collect();
        crates.push(libraries.len());
        let output = Command::new("rustfmt")
            .args([
                "--check",
                "--edition",
                "2024",
                "packages/-lib.rs",
                "packages/-build.rs",
            ])
            .args(
                libraries
                    .iter()
                    .map(|file| file.with_file_name("-build.rs"))
                    .filter(|file| file.exists()),
            )
            .args(libraries)
            .current_dir(root)
            .output()
            .unwrap();
        let changes = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{split} {changes}");

        // Back to one crate, nothing of the others is left.
        settings(root, "");
        generate(root);
        assert!(!root.join("packages/-crates").exists());
        assert!(!root.join("flatcap.lock").exists());
    }
    // `made` and `user` are one, because the tests of the first use the second.
    assert_eq!(crates, [0, 0, 3, 9]);
}

#[test]
fn a_change_compiles_only_the_crates_that_use_it() {
    let dir = varied();
    let root = dir.path();
    settings(root, PACKAGES);
    let (_, _, said) = flatcap(root, &["generate"]);
    let circle =
        "these use each other, so they are one crate: @-/org.example.made, @-/org.example.user";
    assert!(said.contains(circle), "{said}");
    let check = ["check", "-p", "demo"];
    assert!(compiled(root, &check).len() > 5);
    let change = |file: &str| {
        // Cargo tells by the time of the change.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let file = format!("packages/org/example/{file}");
        write(root, &file, &(read(root, &file) + "// Changed.\n"));
        compiled(root, &check)
    };
    assert_eq!(change("frame/tick/step.rs"), ["app", "demo", "frame_tick"]);
    assert_eq!(change("made/code.rs"), ["demo", "made"]);
    assert_eq!(change("testing/+.rs"), ["demo", "testing"]);
}

#[test]
fn only_crates_that_ask_for_it_have_a_build_script() {
    let dir = root();
    let root = dir.path();
    settings(root, PACKAGES);
    let macros = "#[macro_export]\nmacro_rules! folder {\n    () => {\n        env!(\"CARGO_MANIFEST_DIR\")\n    };\n}\n";
    let asks = "pub const NAME: &str = env!(\"CARGO_PKG_NAME\");\n";
    let tested = "#[cfg(test)]\n#[path = \"__tests__/code.rs\"]\nmod tests;\n";
    let test = "#[test]\nfn finds() {\n    assert!(env!(\"CARGO_MANIFEST_DIR\").ends_with(\"packages\"));\n}\n";
    let lists = |other: &str| json!({ "dependencies": { other: "workspace:*" } });
    package(root, "plain", json!({}), &[("+.rs", "pub fn one() {}\n")]);
    package(root, "asks", json!({}), &[("+.rs", asks)]);
    let files = [("+.rs", tested), ("__tests__/code.rs", test)];
    package(root, "tested", json!({}), &files);
    let files = [("+.rs", ""), ("build.rs", "pub fn main() {}\n")];
    package(root, "own", json!({}), &files);
    package(root, "macros", json!({}), &[("+.rs", macros)]);
    package(
        root,
        "uses",
        lists("@-/org.example.macros"),
        &[("+.rs", WIRING)],
    );
    generate(root);
    let scripted = |name: &str| {
        let folder = format!("packages/-crates/org_example_{name}");
        let listed = read(root, &format!("{folder}/Cargo.toml")).contains("build = ");
        assert_eq!(
            root.join(folder).join("-build.rs").exists(),
            listed,
            "{name}"
        );
        listed
    };
    let names = ["plain", "asks", "tested", "own", "macros", "uses"];
    let expected = [false, true, true, true, true, true];
    assert_eq!(names.map(scripted), expected);
    assert_eq!(passed(&cargo(root, &["test", "--workspace"])).len(), 1);
    // One that no longer asks loses its script.
    write(root, "packages/org/example/asks/+.rs", "");
    generate(root);
    assert!(!scripted("asks"));
}

#[test]
fn each_crate_lists_only_what_its_packages_use() {
    let dir = varied();
    let root = dir.path();
    settings(root, PACKAGES);
    generate(root);
    let part = |name: &str| {
        read(
            root,
            &format!("packages/-crates/org_example_{name}/Cargo.toml"),
        )
    };
    assert!(part("made").contains("outside = { workspace = true, optional = true }"));
    assert!(!part("util").contains("dependencies]"), "{}", part("util"));
    let tick: toml::Table = part("frame_tick").parse().unwrap();
    let names = |key: &str| {
        tick[key]
            .as_table()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names("dependencies"),
        ["frame_menu", "frame", "util"].map(|name| format!("package-org_example_{name}"))
    );
    assert_eq!(names("dev-dependencies"), ["package-org_example_testing"]);
}

#[test]
fn a_crate_with_one_package_lists_what_that_needs_without_features() {
    let dir = workspace();
    let root = dir.path();
    outside(root);
    let fakes = json!({ "features": { "fake": [] } });
    let code = "pub const FAKE: bool = cfg!(feature = \"fake\");\n";
    package(root, "fakes", fakes, &[("+.rs", code)]);
    // These use each other, so they are one crate.
    let one = json!({ "dev-dependencies": { "@-/org.example.two": "workspace:*" } });
    let code = "include!(\"-packages.rs\");\n\npub const ONE: u8 = 1;\n\n#[test]\nfn two() {\n    assert_eq!(org_example_two::TWO, 2);\n}\n";
    package(root, "one", one, &[("+.rs", code)]);
    let mut two = uses(&["one", "util"]);
    two["dependencies"]["outside"] = json!({ "workspace": true, "optional": true });
    // Another package has a feature of this name, and always has the library.
    two["features"] = json!({ "loud": ["dep:outside", "outside?/more"] });
    let code = "include!(\"-packages.rs\");\n\npub const TWO: u32 = org_example_one::ONE as u32 * 2;\n\npub fn four() -> u32 {\n    org_example_util::double(TWO)\n}\n";
    package(root, "two", two, &[("+.rs", code)]);
    let plain = json!({
        "dependencies": {
            "@-/org.example.util": "workspace:*",
            "@-/org.example.fakes": { "features": ["fake"] },
            "@-/org.example.frame": { "optional": true },
            "outside": "catalog:",
        },
        "dev-dependencies": { "@-/org.example.testing": "workspace:*" },
        "target": { "cfg(unix)": { "dependencies": { "@-/org.example.two": "workspace:*" } } },
        "features": { "extra": ["dep:@-/org.example.frame"], "loud": ["outside/more"] },
    });
    let entry = "include!(\"-packages.rs\");\n\nmod code;\n#[cfg(feature = \"extra\")]\npub fn begin() -> u32 {\n    code::start()\n}\npub use org_example_util as util;\n";
    let code = "#[cfg(feature = \"extra\")]\npub(super) fn start() -> u32 {\n    super::org_example_frame::Session::start().0\n}\n\n#[test]\nfn plain() {\n    use super::{org_example_fakes::FAKE, org_example_testing::EXPECTED};\n    assert_eq!(super::util::double(21), EXPECTED);\n    assert!(FAKE);\n    assert_eq!(outside::MORE, cfg!(feature = \"loud\"));\n    #[cfg(unix)]\n    assert_eq!(super::org_example_two::four(), 4);\n    #[cfg(feature = \"extra\")]\n    assert_eq!(start(), 21);\n}\n";
    package(root, "plain", plain, &[("+.rs", entry), ("code.rs", code)]);
    settings(root, PACKAGES);
    generate(root);

    let file = |name: &str| read(root, &format!("packages/-crates/org_example_{name}"));
    let manifest: Value = {
        let text: toml::Table = file("plain/Cargo.toml").parse().unwrap();
        serde_json::to_value(text).unwrap()
    };
    let part = |name: &str| {
        json!({
            "package": format!("demo-package-org_example_{name}"),
            "path": format!("../org_example_{name}"),
            "default-features": false,
        })
    };
    let with = |name: &str, key: &str, value: Value| {
        let mut part = part(name);
        part[key] = value;
        part
    };
    assert_eq!(
        manifest["dependencies"],
        json!({
            "package-org_example_util": part("util"),
            "package-org_example_fakes": with("fakes", "features", json!(["fake"])),
            "package-org_example_frame": with("frame", "optional", json!(true)),
            "outside": { "workspace": true },
        })
    );
    assert_eq!(
        manifest["dev-dependencies"],
        json!({ "package-org_example_testing": part("testing") })
    );
    // More than one package can be in that crate, so it has to be told which.
    assert_eq!(
        manifest["target"]["cfg(unix)"]["dependencies"],
        json!({ "package-org_example_one": with("one", "features", json!(["org_example_two"])) })
    );
    assert_eq!(
        manifest["features"],
        json!({
            "extra": ["package-org_example_frame/org_example_frame"],
            "loud": ["outside/more"],
            "org_example_plain": [],
            "org_example_plain+unix": [],
        })
    );
    // One that the entry file re-exports as a whole has to be public here too.
    let library = file("plain/-lib.rs");
    for lines in [
        "\n\n#[allow(unused_imports)]\npub use package_org_example_util::org_example_util;\n",
        "\n\n#[allow(unused_imports)]\nuse package_org_example_fakes::org_example_fakes;\n",
        "\n#[cfg(feature = \"extra\")]\n#[allow(unused_imports)]\nuse package_org_example_frame::org_example_frame;\n",
        "\n#[cfg(unix)]\n#[allow(unused_imports)]\nuse package_org_example_one::org_example_two;\n",
        "\n#[cfg(test)]\n#[allow(unused_imports)]\nuse package_org_example_testing::org_example_testing;\n",
        "\n\n#[path = \"../../org/example/plain/+.rs\"]\npub mod org_example_plain;\n",
    ] {
        assert!(library.contains(lines), "{lines} {library}");
    }

    // With two packages, features still say which of them is there and what it needs.
    let both = file("one/Cargo.toml");
    let two =
        "org_example_two = [\"org_example_one\", \"package-org_example_util/org_example_util\"]\n";
    assert!(both.contains(two), "{both}");
    assert!(
        both.contains("default-features = false, optional = true }"),
        "{both}"
    );
    assert!(
        both.contains("outside = { workspace = true, optional = true }"),
        "{both}"
    );
    let library = file("one/-lib.rs");
    for lines in [
        "\n#[cfg(feature = \"org_example_two\")]\n#[allow(unused_imports)]\nuse package_org_example_util::org_example_util;\n",
        "\n#[cfg(feature = \"org_example_two\")]\n#[path = ",
    ] {
        assert!(library.contains(lines), "{lines} {library}");
    }
    let shared = read(root, "packages/-lib.rs");
    let lines = "\n#[cfg(feature = \"org_example_two\")]\n#[allow(unused_imports)]\npub use package_org_example_one::org_example_two;\n";
    assert!(shared.contains(lines), "{shared}");
    assert!(!shared.contains("::*"), "{shared}");

    for more in [
        &[][..],
        &["--features", "extra"],
        &["--features", "extra,loud"],
    ] {
        let shown = cargo(root, &[&["test", "--workspace"][..], more].concat());
        assert!(
            shown.contains("org_example_plain::code::plain ... ok"),
            "{shown}"
        );
    }
    // It needs no features to compile, so not the crate that turns them on either.
    cargo(root, &["test", "-p", "demo-package-org_example_plain"]);
}

#[test]
fn a_package_stays_on_its_line_when_its_dependencies_change() {
    let dir = root();
    let root = dir.path();
    settings(
        root,
        &format!(r#"{PACKAGES},"attributes":["recursion_limit = \"256\""]"#),
    );
    for name in ["util", "more"] {
        package(root, name, json!({}), &[("+.rs", "pub fn go() {}\n")]);
    }
    // These use each other, so they are one crate.
    let one = json!({ "dev-dependencies": { "@-/org.example.two": "workspace:*" } });
    package(root, "one", one, &[("+.rs", WIRING)]);
    // The library, once `plain` and `two` use these packages.
    let library = |part: &str, names: &[&str]| {
        let entry = format!("{WIRING}pub use org_example_util as util;\n");
        package(root, "plain", uses(names), &[("+.rs", &entry)]);
        let two = [&["one"][..], names].concat();
        package(root, "two", uses(&two), &[("+.rs", WIRING)]);
        generate(root);
        cargo(root, &["check", "--workspace", "--tests"]);
        read(
            root,
            &format!("packages/-crates/org_example_{part}/-lib.rs"),
        )
    };
    let line = |library: &str, start: &str| {
        let found = library.lines().position(|line| line.starts_with(start));
        found.unwrap_or_else(|| panic!("{start} {library}"))
    };
    for (part, modules) in [("plain", &["plain"][..]), ("one", &["one", "two"])] {
        let before = library(part, &["util"]);
        let after = library(part, &["util", "more"]);
        assert!(!before.contains("::org_example_more;"), "{before}");
        assert!(after.contains("::org_example_more;"), "{after}");
        for library in [&before, &after] {
            let opening =
                "// Generated by flatcap. Do not edit.\n#![recursion_limit = \"256\"]\n\n";
            assert!(library.starts_with(opening), "{library}");
        }
        for module in modules {
            let module = format!("pub mod org_example_{module};");
            let at = line(&after, &module);
            assert_eq!(line(&before, &module), at, "{before}{after}");
            assert!(at < line(&after, "use "), "{after}");
        }
        if part == "plain" {
            let module = line(&after, "pub mod ");
            assert!(module < line(&after, "pub use "), "{after}");
        }
    }
}

#[test]
fn slices_stay_as_they_are_saved() {
    let dir = varied();
    let root = dir.path();
    settings(root, SLICES);
    generate(root);
    let lock = || read(root, "flatcap.lock");
    let first = lock();
    assert!(first.starts_with("# Generated by flatcap"), "{first}");
    package(root, "added", uses(&["util"]), &[("+.rs", WIRING)]);
    let (status, _, said) = flatcap(root, &["generate"]);
    assert_eq!(status, 0, "{said}");
    assert!(
        said.contains("1 package is newer than the groups in flatcap.lock"),
        "{said}"
    );
    assert_eq!(lock(), first);
    assert!(cargo(root, &["test", "--workspace"]).contains("steps ... ok"));
    let (_, _, said) = flatcap(root, &["generate", "--regroup"]);
    assert!(!said.contains("newer"), "{said}");
    assert!(lock().contains("org_example_added"));
    let grouped = lock();
    settings(root, r#","split":{"slices":2}"#);
    generate(root);
    assert_ne!(lock(), grouped);
    assert!(cargo(root, &["test", "--workspace"]).contains("steps ... ok"));
    // A file of somebody else is not flatcap's to replace.
    write(root, "flatcap.lock", "mine");
    let (status, _, said) = flatcap(root, &["generate"]);
    assert_eq!(status, 1);
    assert!(said.contains("flatcap.lock"), "{said}");
    assert_eq!(lock(), "mine");
}

#[test]
fn what_works_in_one_crate_only_is_explained() {
    let dir = workspace();
    let root = dir.path();
    package(
        root,
        "testing",
        json!({}),
        &[("+.rs", "#![cfg(test)]\npub const EXPECTED: u32 = 42;\n")],
    );
    let script = "pub fn main() {\n    println!(env!(\"CARGO_MANIFEST_DIR\"));\n}\n";
    package(
        root,
        "util",
        json!({}),
        &[
            ("+.rs", "pub fn double(n: u32) -> u32 {\n    n * 2\n}\n"),
            ("build.rs", script),
        ],
    );
    settings(root, PACKAGES);
    let said = problems(root);
    assert!(
        said.contains("testing/package.json: #![cfg(test)] hides this package"),
        "{said}"
    );
    assert!(
        said.contains("build.rs must not use env!(\"CARGO_MANIFEST_DIR\")"),
        "{said}"
    );
}
