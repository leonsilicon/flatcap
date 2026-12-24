//! Cuts a small crate, and builds it with Cargo.

use cargo_knife::{cut, slice, Crate, Module, Slice};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use toml::Table;

fn module(name: &str, size: u64, uses: &[usize]) -> Module {
    Module {
        code: format!("#[cfg(feature = \"{name}\")]\n#[path = \"{name}/+.rs\"]\npub mod {name};"),
        size,
        uses: uses.to_vec(),
    }
}

fn sized(sizes: &[u64], uses: &[&[usize]]) -> Vec<Module> {
    let modules = sizes.iter().zip(uses);
    modules
        .map(|(size, uses)| module("m", *size, uses))
        .collect()
}

#[test]
fn a_part_uses_only_itself_and_the_parts_before_it() {
    // The last module is used by all others.
    let modules = sized(&[1, 1, 1, 1], &[&[3], &[0, 3], &[1], &[]]);
    assert_eq!(cut(&modules, 4), [[3], [0], [1], [2]]);
    assert_eq!(cut(&modules, 2), [[0, 3], [1, 2]]);
}

#[test]
fn the_largest_part_is_as_small_as_the_order_allows() {
    let alone: &[usize] = &[];
    let modules = sized(&[5, 1, 1, 4, 3, 3], &[alone; 6]);
    assert_eq!(cut(&modules, 3), [vec![0, 1], vec![2, 3], vec![4, 5]]);
    // One module is larger than all others together: more parts would not help.
    let modules = sized(&[1, 90, 1, 1], &[alone; 4]);
    assert_eq!(cut(&modules, 4), [vec![0], vec![1], vec![2, 3]]);
}

#[test]
fn modules_that_use_each_other_stay_together() {
    let modules = sized(&[1, 1, 1, 1], &[&[1], &[2], &[0], &[2]]);
    assert_eq!(cut(&modules, 9), [vec![0, 1, 2], vec![3]]);
}

#[test]
fn there_is_always_a_crate() {
    assert_eq!(cut(&[], 4), [[0; 0]]);
    let modules = sized(&[1, 2], &[&[], &[0]]);
    assert_eq!(cut(&modules, 1), [[0, 1]]);
    assert_eq!(cut(&modules, 0), [[0, 1]]);
    let modules = sized(&[0, 0], &[&[], &[0]]);
    assert_eq!(cut(&modules, 3), [[0, 1]]);
}

const MANIFEST: &str = r#"
[package]
name = "demo-crate"
version = "1.2.3"
edition = "2021"
build = "make.rs"

[lib]
path = "root.rs"

[[bin]]
name = "show"
path = "show.rs"
required-features = ["d"]

[[test]]
name = "whole"
path = "whole.rs"
required-features = ["c"]

[features]
default = ["a", "b", "c", "d"]
a = []
b = ["a"]
c = ["b", "dep:beside"]
d = ["c"]
loud = []

[dependencies]
beside = { path = "../beside", optional = true }
other = { path = "../other", optional = true }

[target.'cfg(all())'.dependencies]
renamed = { path = "../always", package = "always" }

[dev-dependencies]
demo-crate = { path = ".", default-features = false, features = ["loud"] }

[lints.rust]
unused = "deny"
"#;

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// Four modules, each of which uses the one before it, and `a` a macro of its own.
fn workspace(root: &Path) {
    for name in ["beside", "other", "always"] {
        let manifest = format!("[package]\nname = \"{name}\"\nedition = \"2021\"\n");
        write(root, &format!("{name}/Cargo.toml"), &manifest);
        let library = "pub fn ten() -> u32 {\n    10\n}\n";
        write(root, &format!("{name}/src/lib.rs"), library);
    }
    let files = [
        ("Cargo.toml", "[workspace]\nresolver = \"3\"\nmembers = [\"crate\", \"app\"]\n"),
        ("app/Cargo.toml", "[package]\nname = \"app\"\nedition = \"2021\"\n\n[dependencies]\ndemo-crate = { path = \"../crate\", default-features = false, features = [\"d\", \"other\"] }\n"),
        ("app/src/main.rs", "fn main() {\n    println!(\"{}\", demo_crate::d::text());\n}\n"),
        ("crate/a/+.rs", r#"#[macro_export]
macro_rules! one {
    () => {
        $crate::a::ONE
    };
}
pub use one;

pub const ONE: u32 = 1;

pub fn place() -> [&'static str; 6] {
    [
        module_path!(),
        std::any::type_name::<Mark>(),
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
        env!("CARGO_MANIFEST_DIR"),
        env!("CARGO_MANIFEST_PATH"),
    ]
}

pub struct Mark;

#[cfg(test)]
mod tests {
    #[test]
    fn is_loud() {
        assert!(cfg!(feature = "loud"));
    }
}
"#),
        ("crate/b/+.rs", r#"/// ```
/// assert_eq!(demo_crate::b::two(), 2);
/// ```
pub fn two() -> u32 {
    crate::a::one!() + super::a::ONE
}

pub const MADE: &str = env!("MADE");

#[cfg(test)]
mod tests {
    #[test]
    fn adds() {
        assert_eq!(super::two(), 2);
    }
}
"#),
        ("crate/c/+.rs", "pub fn twelve() -> u32 {\n    crate::b::two() + beside::ten()\n}\n"),
        ("crate/d/+.rs", r#"pub fn text() -> String {
    let other = cfg!(feature = "other");
    let (twelve, made) = (crate::c::twelve(), crate::b::MADE);
    let ten = renamed::ten();
    format!("{twelve} {ten} {made} {other} {:?}", crate::a::place())
}

#[cfg(test)]
mod tests {
    #[test]
    fn says_twelve() {
        assert!(super::text().starts_with("12 10 "));
    }
}
"#),
        ("crate/show.rs", "fn main() {\n    println!(\"{}\", demo_crate::d::text());\n}\n"),
        ("crate/whole.rs", "#[test]\nfn runs() {\n    assert_eq!(demo_crate::c::twelve(), 12);\n    assert!(cfg!(feature = \"loud\"));\n}\n"),
    ];
    for (file, text) in files {
        write(root, file, text);
    }
}

/// Only `b` has a build script, which wants to know where the crate is.
fn build_script(modules: &[usize], crate_folder: Option<&str>) -> Option<String> {
    modules.contains(&1).then(|| {
        let folder = match crate_folder {
            Some(_) => "crate_folder()",
            None => "std::path::PathBuf::from(std::env::var_os(\"CARGO_MANIFEST_DIR\").unwrap())",
        };
        format!(
            "{}\nfn main() {{\n    let folder = {folder};\n    println!(\"cargo::rustc-env=MADE={{}}\", folder.join(\"b\").is_dir());\n}}\n",
            crate_folder.unwrap_or_default()
        )
    })
}

fn cut_crate(root: &Path, most: usize) -> Vec<Slice> {
    let always = root.join("always").display().to_string();
    let manifest: Table = MANIFEST.replace("../always", &always).parse().unwrap();
    let modules = [
        module("a", 10, &[]),
        module("b", 10, &[0]),
        module("c", 10, &[1]),
        module("d", 10, &[2, 0]),
    ];
    let slices = slice(
        &Crate {
            manifest: &manifest,
            notice: "Generated by a test. Do not edit.",
            attributes: &["recursion_limit = \"256\"".to_string()],
            modules: &modules,
            build_script: &build_script,
            folder: "slices",
        },
        most,
    )
    .unwrap();
    for (file, text) in slices.iter().flat_map(|slice| &slice.files) {
        write(root, &format!("crate/{file}"), text);
    }
    slices
}

fn cargo(root: &Path, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO"))
        .args(args)
        .current_dir(root)
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_TARGET_DIR", root.join("target"))
        .env_remove("RUSTC_WRAPPER")
        .env_remove("RUSTDOC")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {stderr}");
    assert!(!stderr.contains("warning"), "{args:?}: {stderr}");
    String::from_utf8(output.stdout).unwrap()
}

/// The names of the tests that ran, but for where the documentation test is.
fn tests(output: &str) -> BTreeSet<&str> {
    let passed = output.lines().filter_map(|line| {
        let name = line.strip_prefix("test ")?.strip_suffix(" ... ok")?;
        Some(name.rsplit(" - ").next().unwrap())
    });
    passed.collect()
}

#[test]
fn a_crate_in_slices_does_what_it_did_whole() {
    let dir = tempfile::tempdir().unwrap();
    let root = &fs::canonicalize(dir.path()).unwrap();
    workspace(root);

    let whole = cut_crate(root, 1);
    let names: Vec<&str> = whole.iter().map(|slice| slice.name.as_str()).collect();
    assert_eq!(names, ["demo-crate"]);
    let app = cargo(root, &["run", "-q", "-p", "app"]);
    let folder = root.join("crate");
    let manifest = folder.join("Cargo.toml");
    let expected = [
        "demo_crate::a",
        "demo_crate::a::Mark",
        "demo-crate",
        "1.2.3",
        folder.to_str().unwrap(),
        manifest.to_str().unwrap(),
    ];
    assert_eq!(app, format!("12 10 true true {expected:?}\n"));
    let shown = cargo(root, &["run", "-q", "-p", "demo-crate"]);
    let before = cargo(root, &["test", "-p", "demo-crate"]);
    assert_eq!(tests(&before).len(), 5, "{before}");

    let slices = cut_crate(root, 4);
    let names: Vec<&str> = slices.iter().map(|slice| slice.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "demo-crate-slice-1",
            "demo-crate-slice-2",
            "demo-crate-slice-3",
            "demo-crate"
        ]
    );
    let modules: Vec<&[usize]> = slices.iter().map(|slice| &*slice.modules).collect();
    assert_eq!(modules, [&[0], &[1], &[2], &[3]]);
    assert_eq!(cargo(root, &["run", "-q", "-p", "app"]), app);
    assert_eq!(cargo(root, &["run", "-q", "-p", "demo-crate"]), shown);
    let packages: Vec<&str> = names.iter().flat_map(|name| ["-p", *name]).collect();
    let after = cargo(root, &[&["test"], &*packages].concat());
    assert_eq!(tests(&after), tests(&before));
    // A slice has every feature of the crate, and passes it on to those before it.
    let only = ["check", "-p", "demo-crate", "--no-default-features"];
    cargo(root, &only);
    cargo(root, &[&only[..], &["--features", "b,other"]].concat());
}

#[test]
fn the_crate_has_no_build_script_that_none_of_its_modules_needs() {
    let dir = tempfile::tempdir().unwrap();
    let slices = cut_crate(dir.path(), 2);
    let files = |slice: &Slice| slice.files.keys().cloned().collect::<Vec<_>>();
    assert_eq!(
        files(&slices[0]),
        ["make-1.rs", "root-1.rs", "slices/1/Cargo.toml"]
    );
    assert_eq!(files(&slices[1]), ["Cargo.toml", "root.rs"]);
    let manifest: Table = slices[1].files["Cargo.toml"].parse().unwrap();
    assert_eq!(manifest["package"]["build"].as_bool(), Some(false));
}

#[test]
fn what_cannot_be_cut_is_refused() {
    let refused = |manifest: &str| {
        let manifest: Table = manifest.parse().unwrap();
        let whole = Crate {
            manifest: &manifest,
            notice: "",
            attributes: &[],
            modules: &[module("a", 1, &[])],
            build_script: &|_, _| None,
            folder: "slices",
        };
        slice(&whole, 2).unwrap_err()
    };
    let error = refused("[package]\nname = \"a\"\nlinks = \"z\"\n");
    assert_eq!(error, "a has package.links, which only one crate can have");
    let error = refused("[package]\nname = \"a\"\n[lib]\nproc-macro = true\n");
    assert_eq!(error, "a is a procedural macro, which exports no modules");
    assert_eq!(refused(""), "the manifest has no package.name");
}
