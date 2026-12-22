//! End to end: Cargo manifests and module wiring generated from package.json, built with Cargo.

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
    assert!(!root.join("crates").exists());
    stderr
}

/// The rule, message id and `file:line` of each finding of the two rules about generated crates.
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

fn cargo(root: &Path, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO"))
        .args(args)
        .arg("--offline")
        .current_dir(root)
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

/// Every file under packages/ that a person writes, except package.json.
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
    visit(&root.join("packages"), &mut out);
    out
}

fn root() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "package.json",
        r#"{"private":true,"type":"module","workspaces":["packages/**"],"flatcap":{"cratesDir":"crates"}}"#,
    );
    write(
        dir.path(),
        "Cargo.toml",
        "[workspace]\nresolver = \"3\"\nmembers = [\"crates/*\"]\n\n[workspace.package]\nedition = \"2024\"\n\n[workspace.lints.rust]\nnon_snake_case = \"allow\"\nunused = \"warn\"\n",
    );
    dir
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
        json!({ "dependencies": { "@-/org.example.frame._menu": "workspace:*" } }),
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
    package(root, "frame/tick", tick(false), &[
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
            ("__tests__/run.rs", "#[test]\nfn runs() {\n    assert_eq!(org_example_app::run(), 42);\n}\n"),
        ],
    );
    dir
}

/// tick's `cargo` field; Cargo needs a package with features to be a crate.
fn tick(features: bool) -> Value {
    let mut cargo = json!({
        "dependencies": {
            "@-/org.example.frame": "workspace:*",
            "@-/org.example.frame._menu": "workspace:*",
            "@-/org.example.util": "workspace:*",
        },
        "dev-dependencies": { "@-/org.example.testing": "workspace:*" },
    });
    if features {
        cargo["features"] = json!({ "slow": [] });
    }
    cargo
}

fn crates(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root.join("crates"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn a_package_that_has_to_be_a_crate_keeps_its_code() {
    let dir = workspace();
    let root = dir.path();
    let (status, stale, _) = flatcap(root, &["generate", "--check"]);
    assert_eq!(status, 1);
    assert!(
        stale.contains("crates/org-example-util/Cargo.toml"),
        "{stale}"
    );
    generate(root);
    assert_eq!(flatcap(root, &["generate", "--check"]).0, 0);
    assert_eq!(findings(root), []);
    // frame and frame/_menu are one layer; frame/tick is above them, because it also uses util. app's test
    // names no other package, but it could, so frame/tick keeps a crate of its own name.
    let names = |list: &[&str]| -> Vec<String> {
        list.iter().map(|n| format!("org-example-{n}")).collect()
    };
    let expected = names(&["app", "frame-layer1", "frame-tick", "testing", "util"]);
    assert_eq!(crates(root), expected);
    let before = sources(root);
    let tests = cargo(root, &["test", "--workspace"]);
    assert!(tests.contains("step::tests::steps ... ok"), "{tests}");
    assert!(tests.contains("runs ... ok"), "{tests}");

    // With features, Cargo needs tick to be a crate, and _menu alone is left in the layer below.
    package(root, "frame/tick", tick(true), &[]);
    package(
        root,
        "frame",
        json!({ "features": { "x": [] }, "dependencies": { "@-/org.example.frame._menu": "workspace:*" } }),
        &[],
    );
    generate(root);
    assert_eq!(findings(root), []);
    assert_eq!(
        crates(root),
        names(&[
            "app",
            "frame",
            "frame-_menu",
            "frame-tick",
            "testing",
            "util"
        ])
    );
    assert_eq!(sources(root), before);
    let tests = cargo(root, &["test", "--workspace"]);
    assert!(tests.contains("step::tests::steps ... ok"), "{tests}");
    assert!(tests.contains("runs ... ok"), "{tests}");
}

#[test]
fn generated_files_that_git_ignores_are_kept_up_to_date() {
    let dir = workspace();
    let root = dir.path();
    write(
        root,
        ".gitignore",
        "/crates/\n-packages.rs\n/packages/org/example/ignored/\n",
    );
    // Git leaves this package out, so it is no part of the workspace.
    package(root, "ignored", json!({}), &[("+.rs", "")]);
    generate(root);
    assert!(!crates(root).contains(&"org-example-ignored".to_string()));
    assert_eq!(flatcap(root, &["generate", "--check"]).0, 0);
    let wiring = root.join("packages/org/example/frame/-packages.rs");
    let expected = fs::read_to_string(&wiring).unwrap();
    fs::write(&wiring, expected.replace("menu", "menus")).unwrap();
    let (status, stale, _) = flatcap(root, &["generate", "--check"]);
    assert_eq!(
        (status, stale.trim()),
        (1, "packages/org/example/frame/-packages.rs")
    );
    let found = flatcap(
        root,
        &["check", "--rule", "rust-packages", "--format", "json"],
    )
    .1;
    assert!(found.contains("staleRustPackages"), "{found}");

    // A package that is gone takes its crate and its wiring with it.
    fs::remove_dir_all(root.join("packages/org/example/app")).unwrap();
    generate(root);
    assert_eq!(fs::read_to_string(&wiring).unwrap(), expected);
    assert!(!root.join("crates/org-example-app").exists());
    assert_eq!(flatcap(root, &["generate", "--check"]).0, 0);
}

#[test]
fn rustfmt_reaches_shared_packages_and_leaves_generated_files_alone() {
    let dir = workspace();
    let root = dir.path();
    generate(root);
    let format = || {
        let output = Command::new("rustfmt")
            .args(["--edition", "2024", "--check", "-l"])
            .arg(root.join("crates/org-example-frame-layer1/lib.rs"))
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(format(), "");
    write(
        root,
        "packages/org/example/frame/session.rs",
        "pub   struct Session(pub u32);\n",
    );
    assert!(format().contains("frame/session.rs"));
}

#[test]
fn the_manifest_carries_every_cargo_key() {
    let dir = root();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\n[workspace.package]\nedition = \"2024\"\nversion = \"1.2.3\"\nlicense = \"MIT\"\n[workspace.dependencies]\nserde = \"1\"\n",
    );
    package(
        root,
        "util",
        json!({ "features": { "fast": [] } }),
        &[("+.rs", "")],
    );
    package(
        root,
        "native",
        json!({
            "package": { "license": null, "links": "z", "metadata": { "docs.rs": { "all-features": true } } },
            "lib": { "crate-type": ["cdylib", "rlib"] },
            "bin": [{ "name": "native", "path": "_native.rs", "required-features": ["cli"] }],
            "test": [{ "name": "it", "path": "__tests__/it.rs" }],
            "features": { "cli": ["dep:clap"], "fast": ["@-/org.example.util/fast"] },
            "dependencies": {
                "clap": { "version": "4", "optional": true },
                "serde": { "workspace": true, "features": ["derive"] },
                "@-/org.example.util": { "default-features": false },
            },
            "build-dependencies": { "cc": "1.0" },
            "target": { "cfg(target_os = \"macos\")": { "dependencies": { "serde": "catalog:" } } },
        }),
        &[
            ("+.rs", ""),
            ("_native.rs", "fn main() {}\n"),
            ("build.rs", "fn main() {}\n"),
            ("__tests__/it.rs", ""),
        ],
    );
    generate(root);
    let text = fs::read_to_string(root.join("crates/org-example-native/Cargo.toml")).unwrap();
    assert_eq!(
        text,
        r#"# Generated by flatcap from packages/org/example/native/package.json. Do not edit.
# A crate of its own because it sets cargo.package.
[package]
name = "org-example-native"
version.workspace = true
edition.workspace = true
build = "../../packages/org/example/native/build.rs"
links = "z"
metadata = { "docs.rs" = { all-features = true } }

[lib]
path = "../../packages/org/example/native/+.rs"
crate-type = ["cdylib", "rlib"]

[[bin]]
name = "native"
path = "../../packages/org/example/native/_native.rs"
required-features = ["cli"]

[[test]]
name = "it"
path = "../../packages/org/example/native/__tests__/it.rs"

[features]
cli = ["dep:clap"]
fast = ["org-example-util/fast"]

[dependencies]
clap = { version = "4", optional = true }
org-example-util = { path = "../org-example-util", default-features = false }
serde = { workspace = true, features = ["derive"] }

[build-dependencies]
cc = "1.0"

[target."cfg(target_os = \"macos\")".dependencies]
serde.workspace = true
"#
    );
    assert!(text.parse::<toml::Table>().is_ok());
}

#[test]
fn packages_of_one_crate_share_its_dependencies() {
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
        refused.contains("serde must be listed the same way as in @-/org.example.a"),
        "{refused}"
    );
    // a wants serde's default features, so the crate they share has them.
    nested(json!({ "version": "1", "default-features": false, "features": ["rc", "derive"] }));
    generate(root);
    let text = fs::read_to_string(root.join("crates/org-example-a-layer1/Cargo.toml")).unwrap();
    assert!(
        text.contains("serde = { version = \"1\", features = [\"derive\", \"rc\"] }"),
        "{text}"
    );
    assert!(
        text.contains("[target.\"cfg(unix)\".dependencies]\nlibc = \"0.2\""),
        "{text}"
    );
}

#[test]
fn conditional_dependencies_are_conditional_in_the_wiring() {
    let dir = root();
    let root = dir.path();
    package(root, "util", json!({}), &[("+.rs", "")]);
    package(root, "gpu", json!({}), &[("+.rs", "")]);
    package(
        root,
        "a",
        json!({
            "features": { "gpu": ["dep:@-/org.example.gpu"] },
            "dependencies": { "@-/org.example.gpu": { "optional": true } },
            "dev-dependencies": { "@-/org.example.util": "workspace:*" },
            "target": { "cfg(windows)": { "dependencies": { "@-/org.example.util": "workspace:*" } } },
        }),
        &[("+.rs", WIRING)],
    );
    generate(root);
    let text = fs::read_to_string(root.join("packages/org/example/a/-packages.rs")).unwrap();
    assert_eq!(
        text,
        "// Generated by flatcap from package.json. Do not edit.\n\n#[cfg(feature = \"gpu\")]\n#[allow(unused_imports)]\nuse ::org_example_gpu;\n\n#[cfg(any(test, windows))]\n#[allow(unused_imports)]\nuse ::org_example_util;\n"
    );
    let manifest = fs::read_to_string(root.join("crates/org-example-a/Cargo.toml")).unwrap();
    assert!(
        manifest.contains("gpu = [\"dep:org-example-gpu\"]"),
        "{manifest}"
    );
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
            "package": { "name": "b" },
            "dependencies": {
                "@-/org.example.a._inner": "workspace:*",
                "@-/org.example.missing": "workspace:*",
                "org-example-a": "1",
                "serde": "catalog:",
                "local": { "path": "../local" },
            },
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
        "b/package.json: remove cargo.package.name; the crate is named org-example-b",
        "@-/org.example.a._inner is protected to @-/org.example.a and its descendants",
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

fn uses(names: &[&str]) -> Value {
    let list = names
        .iter()
        .map(|n| (format!("@-/org.example.{n}"), json!("workspace:*")));
    json!({ "dependencies": Value::Object(list.collect()) })
}

#[test]
fn a_layer_rises_where_dependencies_leave_the_folder() {
    let dir = root();
    let root = dir.path();
    // a/part uses b, and b uses a: no package cycle, but there would be one between two whole folders.
    package(root, "a", uses(&["a.leaf"]), &[("+.rs", WIRING)]);
    package(root, "a/leaf", json!({}), &[("+.rs", "")]);
    package(
        root,
        "a/part",
        uses(&["b", "a.part.inner"]),
        &[("+.rs", WIRING)],
    );
    package(root, "a/part/inner", uses(&["b"]), &[("+.rs", WIRING)]);
    package(root, "b", uses(&["a"]), &[("+.rs", WIRING)]);
    // c/native has to be a crate, and sits between c/shared and c.
    package(
        root,
        "c",
        uses(&["c.native", "c.shared"]),
        &[("+.rs", WIRING)],
    );
    package(
        root,
        "c/native",
        json!({ "features": {}, "dependencies": { "@-/org.example.c.shared": "workspace:*" } }),
        &[("+.rs", WIRING)],
    );
    package(root, "c/shared", json!({}), &[("+.rs", "")]);
    generate(root);
    let expected = ["a-layer1", "a-layer2", "b", "c", "c-native", "c-shared"]
        .map(|n| format!("org-example-{n}"));
    assert_eq!(crates(root), expected);
    let library = |name: &str| {
        fs::read_to_string(root.join(format!("crates/org-example-{name}/lib.rs"))).unwrap()
    };
    assert!(library("a-layer1").contains("pub mod org_example_a;"));
    assert!(library("a-layer1").contains("pub mod org_example_a_leaf;"));
    assert!(library("a-layer2").contains("pub mod org_example_a_part;"));
    cargo(root, &["check", "--workspace"]);
}

#[test]
fn a_package_its_own_tests_come_back_to_is_a_crate_alone() {
    let dir = root();
    let root = dir.path();
    // a's tests use a/testing, which uses a and a/other. If a and a/other shared a crate, a's tests would
    // compile it again and meet two different Other types.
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
        &[
            ("+.rs", "mod other;\npub use other::Other;\n"),
            ("other.rs", "pub struct Other;\n"),
        ],
    );
    let make = "pub fn make() -> super::org_example_a_other::Other {\n    super::org_example_a::take(super::org_example_a_other::Other);\n    super::org_example_a_other::Other\n}\n";
    package(
        root,
        "a/testing",
        uses(&["a", "a.other"]),
        &[
            ("+.rs", &format!("{WIRING}mod make;\npub use make::make;\n")),
            ("make.rs", make),
        ],
    );
    generate(root);
    assert_eq!(
        crates(root),
        [
            "org-example-a",
            "org-example-a-other",
            "org-example-a-testing"
        ]
    );
    assert!(cargo(root, &["test", "--workspace"]).contains("code::tests::takes ... ok"));
}

#[test]
fn crates_outside_the_packages_name_a_package_as_before() {
    let dir = root();
    let root = dir.path();
    package(root, "a", uses(&["a.b"]), &[("+.rs", WIRING)]);
    package(
        root,
        "a/b",
        json!({}),
        &[
            ("+.rs", "mod b;\npub use b::b;\n"),
            ("b.rs", "pub fn b() -> u32 {\n    7\n}\n"),
        ],
    );
    // link is a crate that Cargo.toml describes, and a/top uses it: a/top must sit above a and a/b.
    package(
        root,
        "a/top",
        json!({ "dependencies": { "link": "catalog:" } }),
        &[("+.rs", "")],
    );
    write(
        root,
        "Cargo.toml",
        "[workspace]\nresolver = \"3\"\nmembers = [\"crates/*\", \"apps/app\"]\n\n[workspace.package]\nedition = \"2024\"\n\n[workspace.dependencies]\nlink = { path = \"apps/link\" }\norg-example-a-b = { path = \"crates/org-example-a-b\" }\n",
    );
    write(root, "apps/app/Cargo.toml", "[package]\nname = \"app\"\nedition.workspace = true\n\n[dependencies]\norg-example-a-b.workspace = true\n");
    write(
        root,
        "apps/app/src/main.rs",
        "fn main() {\n    println!(\"{}\", org_example_a_b::b());\n}\n",
    );
    write(root, "apps/link/Cargo.toml", "[package]\nname = \"link\"\nedition = \"2024\"\n\n[dependencies]\norg-example-a-b = { path = \"../../crates/org-example-a-b\" }\n");
    write(
        root,
        "apps/link/src/lib.rs",
        "pub use org_example_a_b::b;\n",
    );
    generate(root);
    assert_eq!(
        crates(root),
        [
            "org-example-a-b",
            "org-example-a-layer1",
            "org-example-a-top"
        ]
    );
    assert_eq!(cargo(root, &["run", "-p", "app"]), "7\n");
}

#[test]
fn packages_that_depend_on_each_other_are_refused() {
    let dir = root();
    let root = dir.path();
    package(
        root,
        "a",
        json!({ "dependencies": { "@-/org.example.b": "workspace:*" } }),
        &[("+.rs", "")],
    );
    package(
        root,
        "b",
        json!({ "dependencies": { "@-/org.example.a": "workspace:*" } }),
        &[("+.rs", "")],
    );
    let refused = problems(root);
    assert!(refused.contains("these packages depend on each other: @-/org.example.a -> @-/org.example.b -> @-/org.example.a"), "{refused}");
}

#[test]
fn a_package_that_reaches_itself_is_refused_unless_only_tests_do() {
    let dir = root();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nresolver = \"3\"\nmembers = [\"crates/*\"]\n\n[workspace.package]\nedition = \"2024\"\n\n[workspace.dependencies]\nlink = { path = \"apps/link\" }\n",
    );
    let link = |table: &str| {
        let manifest = format!("[package]\nname = \"link\"\nedition = \"2024\"\n\n[{table}]\norg-example-a = {{ path = \"../../crates/org-example-a\" }}\n");
        let code = match table {
            "dependencies" => "use org_example_a as _;\n",
            _ => "#[cfg(test)]\nuse org_example_a as _;\n",
        };
        write(root, "apps/link/Cargo.toml", &manifest);
        write(root, "apps/link/src/lib.rs", code);
    };
    let a = |table: &str| {
        let mut cargo = json!({});
        cargo[table] = json!({ "link": "catalog:" });
        let code = match table {
            "dependencies" => "use link as _;\n",
            _ => "#[cfg(test)]\nuse link as _;\n",
        };
        package(root, "a", cargo, &[("+.rs", code)]);
    };
    package(root, "a/b", json!({}), &[("+.rs", "")]);
    a("dependencies");
    link("dependencies");
    let refused = problems(root);
    assert!(
        refused
            .contains("these packages depend on each other: @-/org.example.a -> @-/org.example.a."),
        "{refused}"
    );

    // The tests of link use a, so nothing goes in a circle.
    link("dev-dependencies");
    generate(root);
    assert_eq!(crates(root), ["org-example-a", "org-example-a-layer1"]);
    cargo(root, &["check", "--workspace"]);

    // The tests of a use link, which uses a: Cargo allows it, and a has its crate to itself.
    a("dev-dependencies");
    link("dependencies");
    generate(root);
    assert_eq!(crates(root), ["org-example-a", "org-example-a-b"]);
    cargo(root, &["check", "--workspace", "--tests"]);
}

#[test]
fn a_package_that_exports_a_macro_is_a_crate() {
    let dir = root();
    let root = dir.path();
    package(root, "a", json!({}), &[("+.rs", "")]);
    package(
        root,
        "a/macros",
        json!({}),
        &[(
            "+.rs",
            "#[macro_export]\nmacro_rules! m {\n    () => {};\n}\n",
        )],
    );
    generate(root);
    assert_eq!(crates(root), ["org-example-a", "org-example-a-macros"]);
}

#[test]
fn a_package_for_other_platforms_can_share_a_crate() {
    let dir = root();
    let root = dir.path();
    let other = if cfg!(windows) { "unix" } else { "windows" };
    let gated = format!("#![cfg({other})]\n\npub fn f() {{}}\n");
    package(
        root,
        "a",
        uses(&["a.gated", "a.tests"]),
        &[("+.rs", WIRING)],
    );
    package(root, "a/gated", json!({}), &[("+.rs", &gated)]);
    // Another crate never sees cfg(test) of this one.
    package(root, "a/tests", json!({}), &[("+.rs", "#![cfg(test)]\n")]);
    package(root, "a/last", json!({}), &[("+.rs", "")]);
    package(root, "b", uses(&["a.gated"]), &[("+.rs", WIRING)]);
    let mut bin = uses(&["a.gated"]);
    bin["bin"] = json!([{ "name": "bin", "path": "_bin.rs" }]);
    package(
        root,
        "bin",
        bin,
        &[("+.rs", WIRING), ("_bin.rs", "fn main() {}\n")],
    );
    generate(root);
    assert_eq!(
        crates(root),
        ["a", "a-gated", "a-layer1", "a-tests", "b", "bin"].map(|n| format!("org-example-{n}"))
    );
    let read = |path: &str| fs::read_to_string(root.join(path)).unwrap();
    assert!(read("packages/org/example/b/-packages.rs").contains(&format!("#[cfg({other})]\n")));
    assert!(read("crates/org-example-a-gated/lib.rs").contains(&format!("#[cfg({other})]\n")));
    cargo(root, &["check", "--workspace", "--tests"]);
}

#[test]
fn every_crate_says_what_it_does_with_the_workspace_lints() {
    let dir = root();
    let root = dir.path();
    package(root, "a", json!({}), &[("+.rs", "")]);
    package(root, "a/b", json!({}), &[("+.rs", "")]);
    let mut bin = uses(&["a.b"]);
    bin["bin"] = json!([{ "name": "bin", "path": "_bin.rs" }]);
    bin["lints"] = Value::Null;
    package(
        root,
        "bin",
        bin,
        &[("+.rs", WIRING), ("_bin.rs", "fn main() {}\n")],
    );
    generate(root);
    let end = |name: &str| {
        let manifest = root.join(format!("crates/org-example-{name}/Cargo.toml"));
        let text = fs::read_to_string(manifest).unwrap();
        text.split_once("[lints]\n").unwrap().1.to_string()
    };
    // Several packages, one package under its own name, and one that leaves the lints out.
    assert_eq!(end("a-layer1"), "workspace = true\n");
    assert_eq!(end("a-b"), "workspace = true\n");
    assert_eq!(end("bin"), "");
    cargo(root, &["check", "--workspace"]);
}

#[test]
fn an_optional_dependency_is_a_crate() {
    let dir = root();
    let root = dir.path();
    let cargo = json!({
        "features": { "extra": ["dep:@-/org.example.a.extra"] },
        "dependencies": { "@-/org.example.a.extra": { "optional": true } },
    });
    package(root, "a", cargo, &[("+.rs", WIRING)]);
    package(root, "a/extra", json!({}), &[("+.rs", "")]);
    generate(root);
    assert_eq!(crates(root), ["org-example-a", "org-example-a-extra"]);
}

#[test]
fn unit_tests_in_their_own_file_do_not_make_a_crate() {
    let dir = root();
    let root = dir.path();
    package(root, "a", json!({}), &[("+.rs", WIRING)]);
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
    assert_eq!(crates(root), ["org-example-a-layer1"]);
    assert_eq!(findings(root), []);
    assert!(cargo(root, &["test", "--workspace"]).contains("code::tests::is_one ... ok"));
    // The test file is part of the module, so the same rules hold for it.
    write(
        root,
        "packages/org/example/a/b/__tests__/code.rs",
        "use super::super::super::other;\nuse crate::x;\n",
    );
    let found = findings(root);
    assert!(
        found.contains(&(
            "outsidePath".to_string(),
            "a/b/__tests__/code.rs:1".to_string()
        )),
        "{found:?}"
    );
    assert!(
        found.contains(&(
            "cratePath".to_string(),
            "a/b/__tests__/code.rs:2".to_string()
        )),
        "{found:?}"
    );
}

#[test]
fn separate_crates_holds_folding_back_during_a_migration() {
    let dir = root();
    let root = dir.path();
    package(root, "a", json!({}), &[("+.rs", "")]);
    package(root, "a/old", json!({}), &[("+.rs", "")]);
    package(root, "a/old/deep", json!({}), &[("+.rs", "")]);
    let settings = |list: &str| {
        write(
            root,
            "package.json",
            &format!(
                r#"{{"private":true,"workspaces":["packages/**"],"flatcap":{{"cratesDir":"crates","separateCrates":[{list}]}}}}"#
            ),
        );
    };
    settings(r#""org/example/a/old","org/example/gone""#);
    assert!(problems(root).contains("remove org/example/gone from separateCrates"));
    settings(r#""org/example/a/old""#);
    generate(root);
    assert_eq!(
        crates(root),
        [
            "org-example-a",
            "org-example-a-old",
            "org-example-a-old-deep"
        ]
    );
}

#[test]
fn files_flatcap_did_not_write_are_left_alone() {
    let dir = root();
    let root = dir.path();
    package(root, "a", json!({}), &[("+.rs", "")]);
    write(
        root,
        "crates/org-example-a/Cargo.toml",
        "[package]\nname = \"mine\"\n",
    );
    write(
        root,
        "crates/other/Cargo.toml",
        "[package]\nname = \"other\"\n",
    );
    let (status, _, stderr) = flatcap(root, &["generate"]);
    assert_eq!(status, 1);
    assert!(
        stderr.contains("crates/org-example-a/Cargo.toml is in the way"),
        "{stderr}"
    );
    assert!(
        stderr.contains("crates/other/Cargo.toml was not generated by flatcap"),
        "{stderr}"
    );
    assert!(
        fs::read_to_string(root.join("crates/org-example-a/Cargo.toml"))
            .unwrap()
            .contains("mine")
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
fn nothing_changes_without_crates_dir() {
    let dir = workspace();
    let root = dir.path();
    write(
        root,
        "package.json",
        r#"{"private":true,"type":"module","workspaces":["packages/**"]}"#,
    );
    let (status, _, stderr) = flatcap(root, &["generate"]);
    assert_eq!(status, 2);
    assert!(stderr.contains("set cratesDir"), "{stderr}");
    assert_eq!(findings(root), []);
}
