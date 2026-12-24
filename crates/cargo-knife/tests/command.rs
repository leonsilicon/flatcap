//! Builds a small workspace with Cargo and with `cargo knife`, which have to give the same.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

/// Four modules, each of which uses the one before it, and `e`, which has nothing on this platform. `crate` has them, `app` uses it, and so does `outside`, which is
/// a workspace of its own.
const FILES: &[(&str, &str)] = &[
    ("Cargo.toml", "[workspace]\nresolver = \"3\"\nmembers = [\"crate\", \"app\"]\nexclude = [\"outside\"]\n"),
    ("app/Cargo.toml", "[package]\nname = \"app\"\nedition = \"2021\"\n\n[dependencies]\nmiddle = { path = \"../middle\" }\ndemo-crate = { path = \"../crate\" }\n"),
    ("app/src/main.rs", "fn main() {\n    println!(\"{} {}\", middle::twelve(), demo_crate::d::text());\n}\n"),
    ("middle/Cargo.toml", "[package]\nname = \"middle\"\nedition = \"2021\"\n\n[dependencies]\ndemo-crate = { path = \"../crate\" }\n"),
    ("middle/src/lib.rs", "pub fn twelve() -> u32 {\n    demo_crate::c::twelve()\n}\n"),
    ("outside/Cargo.toml", "[workspace]\n\n[package]\nname = \"outside\"\nedition = \"2021\"\n\n[dependencies]\nmiddle = { path = \"../middle\" }\n"),
    ("outside/src/main.rs", "fn main() {\n    println!(\"{}\", middle::twelve());\n}\n"),
    ("beside/Cargo.toml", "[package]\nname = \"beside\"\nedition = \"2021\"\n"),
    ("beside/src/lib.rs", "pub fn ten() -> u32 {\n    10\n}\n"),
    ("crate/Cargo.toml", r#"[package]
name = "demo-crate"
version = "1.2.3"
edition = "2021"
build = "make.rs"

[package.metadata.knife."root.rs"]
b = ["a"]
c = ["b"]
d = ["a", "c"]

[package.metadata.knife."tests.rs"]

[lib]
path = "root.rs"

[[test]]
name = "all"
path = "tests.rs"

[features]
default = ["a", "b", "c", "d"]
a = []
b = ["a"]
c = ["b", "dep:beside"]
d = ["c"]

[dependencies]
beside = { path = "../beside", optional = true }
"#),
    ("crate/make.rs", r#"fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    println!("cargo::rerun-if-changed=make.rs");
    println!("cargo::rustc-link-search=dependency={out}");
    println!("cargo::rustc-env=MADE=yes");
    std::fs::write(format!("{out}/made.rs"), "pub const FILE: u32 = 5;\n").unwrap();
}
"#),
    ("crate/root.rs", r#"// Generated.
#![recursion_limit = "256"]

#[cfg(feature = "a")]
#[path = "a/+.rs"]
pub mod a;

#[cfg(feature = "b")]
#[path = "b/+.rs"]
pub mod b;

#[cfg(feature = "c")]
#[path = "c/+.rs"]
pub mod c;

#[cfg(feature = "d")]
#[path = "d/+.rs"]
pub mod d;

#[cfg(feature = "d")]
#[path = "e/+.rs"]
pub mod e;

#[cfg(feature = "d")]
#[cfg(not(any()))]
pub mod e {}
"#),
    ("crate/a/+.rs", r#"mod inner;
pub use inner::ONE;

#[macro_export]
macro_rules! one {
    () => {
        $crate::a::ONE
    };
}
pub use one;

include!(concat!(env!("OUT_DIR"), "/made.rs"));

pub fn place() -> [&'static str; 6] {
    [
        module_path!(),
        std::any::type_name::<Mark>(),
        file!(),
        env!("CARGO_PKG_NAME"),
        env!("CARGO_MANIFEST_DIR"),
        env!("MADE"),
    ]
}

pub struct Mark;

#[cfg(test)]
pub mod helper {
    pub fn two() -> u32 {
        2
    }
}
"#),
    ("crate/a/inner.rs", "pub const ONE: u32 = 1;\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn is_one() {\n        assert_eq!(super::ONE, 1);\n    }\n}\n"),
    ("crate/b/+.rs", r#"/// ```
/// assert_eq!(demo_crate::b::two(), 2);
/// ```
pub fn two() -> u32 {
    crate::a::one!() + super::a::ONE
}

#[cfg(test)]
mod tests {
    #[test]
    fn adds() {
        // What another module has only for tests.
        assert_eq!(super::two(), crate::a::helper::two());
    }
}
"#),
    ("crate/c/+.rs", "pub fn twelve() -> u32 {\n    crate::b::two() + beside::ten()\n}\n"),
    ("crate/d/+.rs", r#"pub fn text() -> String {
    format!("{} {} {:?}", crate::c::twelve(), crate::a::FILE, crate::a::place())
}

#[cfg(test)]
mod tests {
    #[test]
    fn says_twelve() {
        assert!(super::text().starts_with("12 5 "));
    }
}
"#),
    ("crate/e/+.rs", "#![cfg(any())]\ncompile_error!(\"not on this platform\");\n"),
    ("crate/tests.rs", "#[path = \".\"]\nmod b {\n    #[path = \"b/tests/main.rs\"]\n    mod main;\n}\n\n#[path = \".\"]\nmod c {\n    #[path = \"c/tests/main.rs\"]\n    mod main;\n}\n"),
    ("crate/b/tests/main.rs", "#[test]\nfn is_two() {\n    assert_eq!(demo_crate::b::two(), 2);\n}\n"),
    ("crate/c/tests/main.rs", "#[test]\nfn is_twelve() {\n    assert_eq!(demo_crate::c::twelve(), 12);\n}\n"),
];

struct Workspace {
    _dir: TempDir,
    root: PathBuf,
}

struct Output {
    ok: bool,
    stdout: String,
    stderr: String,
}

impl Workspace {
    fn new() -> Workspace {
        let dir = tempfile::tempdir().unwrap();
        // The space is there because the lists of files that compilers write need care with it.
        let root = fs::canonicalize(dir.path()).unwrap().join("work space");
        let workspace = Workspace { _dir: dir, root };
        for (file, text) in FILES {
            workspace.write(file, text);
        }
        // About the same size for each, or fewer slices would do as well as four.
        for module in ["a", "b", "c", "d"] {
            let file = format!("crate/{module}/+.rs");
            let text = fs::read_to_string(workspace.root.join(&file)).unwrap();
            workspace.write(&file, &format!("{text}// {}\n", "-".repeat(2000)));
        }
        assert!(workspace.cargo(&["generate-lockfile"]).ok);
        workspace
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn replace(&self, file: &str, from: &str, to: &str) {
        let text = fs::read_to_string(self.root.join(file)).unwrap();
        assert!(text.contains(from), "{file} has no {from}");
        self.write(file, &text.replace(from, to));
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(&self.root)
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_TERM_COLOR", "never")
            .env("CARGO_TARGET_DIR", self.root.join("target"));
        for name in [
            "RUSTC_WRAPPER",
            "RUSTC_WORKSPACE_WRAPPER",
            "RUSTDOC",
            "RUSTFLAGS",
        ] {
            command.env_remove(name);
        }
        command
    }

    fn cargo(&self, args: &[&str]) -> Output {
        run(self.command(env!("CARGO")).args(args))
    }

    fn knife(&self, slices: &str, args: &[&str]) -> Output {
        let mut command = self.command(env!("CARGO_BIN_EXE_cargo-knife"));
        command.env("CARGO", env!("CARGO"));
        run(command.args(["knife", "--slices", slices]).args(args))
    }
}

fn run(command: &mut Command) -> Output {
    let output = command.output().unwrap();
    Output {
        ok: output.status.success(),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

impl Output {
    #[track_caller]
    fn fine(self) -> Output {
        assert!(self.ok, "{}\n{}", self.stdout, self.stderr);
        assert!(!self.stderr.contains("warning"), "{}", self.stderr);
        self
    }

    /// Which crates Cargo compiled.
    fn compiled(&self) -> Vec<&str> {
        let lines = self.stderr.lines().map(str::trim);
        let names = lines.filter_map(|line| {
            let rest = line
                .strip_prefix("Compiling ")
                .or(line.strip_prefix("Checking "))?;
            rest.split(' ').next()
        });
        names.collect()
    }

    /// The names of the tests that ran.
    fn tests(&self) -> BTreeSet<&str> {
        let lines = self.stdout.lines();
        let passed = lines.filter_map(|line| line.strip_prefix("test ")?.strip_suffix(" ... ok"));
        passed.collect()
    }
}

#[test]
fn a_crate_in_slices_does_what_it_does_whole() {
    let (whole, cut) = (Workspace::new(), Workspace::new());
    let of = |output: Output, workspace: &Workspace| {
        output
            .fine()
            .stdout
            .replace(workspace.root.to_str().unwrap(), "")
    };
    let run = ["run", "--locked", "-p", "app"];
    let expected = of(whole.cargo(&run), &whole);
    assert!(expected.starts_with("12 12 5 [\"demo_crate::a\", \"demo_crate::a::Mark\", \"crate/a/+.rs\", \"demo-crate\", \"/crate\", \"yes\"]"), "{expected}");
    let output = cut.knife("4", &run);
    assert!(
        output
            .stderr
            .contains("cargo-knife: compiled demo_crate in 4 slices\n"),
        "{}",
        output.stderr
    );
    assert_eq!(of(output, &cut), expected);
    let release = ["run", "--locked", "--release", "-p", "app"];
    assert_eq!(of(cut.knife("4", &release), &cut), expected);

    let test = ["test", "--locked", "--workspace"];
    let (whole, output) = (whole.cargo(&test).fine(), cut.knife("4", &test).fine());
    assert_eq!(whole.tests().len(), 6, "{}", whole.stdout);
    assert_eq!(output.tests(), whole.tests());
    let said = output.stderr.lines().last().unwrap_or_default();
    assert!(said.contains("demo_crate (tests) in 4 slices"), "{said}");
    assert!(said.contains("all (tests) in 2 slices"), "{said}");
}

#[test]
fn crates_of_another_workspace_find_the_slices() {
    let workspace = Workspace::new();
    let args = ["run", "--manifest-path", "outside/Cargo.toml"];
    let output = workspace.knife("4", &args).fine();
    assert!(
        output.stderr.contains("demo_crate in 4 slices"),
        "{}",
        output.stderr
    );
    assert_eq!(output.stdout, "12\n");
}

#[test]
fn cargo_goes_on_with_what_was_compiled_in_slices() {
    let workspace = Workspace::new();
    let build = ["build", "--workspace"];
    assert_eq!(workspace.knife("3", &build).fine().compiled().len(), 4);
    let again = workspace.knife("4", &build).fine();
    assert_eq!(again.compiled(), [""; 0]);
    assert!(!again.stderr.contains("cargo-knife"), "{}", again.stderr);
    assert_eq!(workspace.cargo(&build).fine().compiled(), [""; 0]);
    // Crates that use it compile without this program, too.
    workspace.replace("app/src/main.rs", "{} {}", "{}, {}");
    let app = workspace.cargo(&["run", "-p", "app"]).fine();
    assert_eq!(app.compiled(), ["app"]);
    assert!(app.stdout.starts_with("12, 12"), "{}", app.stdout);
    let docs = workspace
        .cargo(&["test", "--doc", "-p", "demo-crate"])
        .fine();
    assert_eq!(docs.tests().len(), 1);
}

#[test]
fn a_change_in_any_slice_counts() {
    let workspace = Workspace::new();
    let run = ["run", "-p", "app"];
    workspace.knife("4", &run).fine();
    let start = |file: &str, from: &str, to: &str| {
        workspace.replace(file, from, to);
        let output = workspace.knife("4", &run).fine();
        output.stdout.split(' ').next().unwrap().to_string()
    };
    assert_eq!(start("crate/a/inner.rs", "u32 = 1", "u32 = 3"), "16");
    assert_eq!(start("crate/b/+.rs", "super::a::ONE", "7"), "20");
    let root = "#[cfg(feature = \"a\")]";
    workspace.replace("crate/root.rs", root, &format!("// Changed.\n{root}"));
    assert_eq!(
        workspace.knife("4", &run).fine().compiled(),
        ["demo-crate", "middle", "app"]
    );
}

#[test]
fn messages_are_those_for_one_crate() {
    let workspace = Workspace::new();
    let check = ["check", "-p", "demo-crate"];
    workspace.replace(
        "crate/a/inner.rs",
        "pub const ONE",
        "fn nobody() {}\npub const ONE",
    );
    workspace.replace(
        "crate/d/+.rs",
        "    format!",
        "    let unused = 1;\n    format!",
    );
    let (whole, cut) = (Workspace::new(), workspace);
    for (file, _) in FILES {
        let text = fs::read_to_string(cut.root.join(file)).unwrap();
        whole.write(file, &text);
    }
    let lines = |output: Output| -> BTreeSet<String> {
        assert!(output.ok, "{}", output.stderr);
        let lines = output.stderr.lines();
        let lines = lines.filter(|line| line.contains("warning") || line.contains("-->"));
        lines.map(str::to_owned).collect()
    };
    let expected = lines(whole.cargo(&check));
    assert_eq!(expected.len(), 5, "{expected:?}");
    assert_eq!(lines(cut.knife("4", &check)), expected);
    // Cargo repeats them when there is nothing to compile.
    assert_eq!(lines(cut.knife("4", &check)), expected);

    cut.replace("crate/b/+.rs", "crate::a::one!()", "nothing");
    let output = cut.knife("4", &check);
    assert!(!output.ok);
    assert!(
        output.stderr.contains("--> crate/b/+.rs:5:5"),
        "{}",
        output.stderr
    );
    assert!(
        output
            .stderr
            .contains("could not compile `demo-crate` (lib)"),
        "{}",
        output.stderr
    );
}

#[test]
fn a_dependency_is_unused_only_if_no_slice_uses_it() {
    let workspace = Workspace::new();
    workspace.write(
        "spare/Cargo.toml",
        "[package]\nname = \"spare\"\nedition = \"2021\"\n",
    );
    workspace.write("spare/src/lib.rs", "");
    let from = "beside = { path = \"../beside\", optional = true }";
    let to = "beside = { path = \"../beside\" }\nspare = { path = \"../spare\" }";
    workspace.replace("crate/Cargo.toml", from, to);
    workspace.replace("crate/Cargo.toml", ", \"dep:beside\"", "");
    let check = ["check", "-p", "demo-crate"];
    let of = |output: Output| -> Vec<String> {
        assert!(output.ok, "{}", output.stderr);
        let lines = output.stderr.lines();
        lines
            .filter(|line| line.contains("unused") || line.contains("spare ="))
            .map(str::to_owned)
            .collect()
    };
    let (cut, target) = (
        of(workspace.knife("4", &check)),
        workspace.root.join("target"),
    );
    fs::remove_dir_all(target).unwrap();
    assert_eq!(cut, of(workspace.cargo(&check)));
}

#[test]
fn a_failing_test_fails() {
    let workspace = Workspace::new();
    workspace.replace("crate/b/+.rs", "crate::a::helper::two()", "9");
    let output = workspace.knife("4", &["test", "-p", "demo-crate", "--lib"]);
    assert!(!output.ok);
    assert!(
        output.stdout.contains("test b::tests::adds ... FAILED"),
        "{}",
        output.stdout
    );
    // Those of the slices after it run, as they do in one program.
    assert!(
        output.stdout.contains("test d::tests::says_twelve ... ok"),
        "{}",
        output.stdout
    );
    let one = [
        "test",
        "-p",
        "demo-crate",
        "--lib",
        "--",
        "--exact",
        "d::tests::says_twelve",
    ];
    let output = workspace.knife("4", &one).fine();
    assert_eq!(output.tests(), BTreeSet::from(["d::tests::says_twelve"]));
}

#[test]
fn clippy_sees_every_slice() {
    let workspace = Workspace::new();
    workspace.replace(
        "crate/a/inner.rs",
        "pub const ONE",
        "pub fn long() -> u32 {\n    return 1;\n}\npub const ONE",
    );
    let output = workspace.knife("4", &["clippy", "-p", "demo-crate", "--all-targets"]);
    assert!(output.ok, "{}", output.stderr);
    assert!(
        output.stderr.contains("clippy::needless_return"),
        "{}",
        output.stderr
    );
    assert!(
        output.stderr.contains("--> crate/a/inner.rs:2:5"),
        "{}",
        output.stderr
    );
}

#[cfg(unix)]
#[test]
fn another_wrapper_still_gets_the_other_crates() {
    use std::os::unix::fs::PermissionsExt;
    let workspace = Workspace::new();
    workspace.write(
        "wrapper.sh",
        "#!/bin/sh\necho \"$*\" >> \"$0.log\"\nexec \"$@\"\n",
    );
    let wrapper = workspace.root.join("wrapper.sh");
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    workspace.write(
        ".cargo/config.toml",
        "[build]\nrustc-wrapper = \"./wrapper.sh\"\n",
    );
    workspace.knife("4", &["build", "-p", "app"]).fine();
    let log = fs::read_to_string(workspace.root.join("wrapper.sh.log")).unwrap();
    for name in ["beside", "middle", "app"] {
        assert!(log.contains(&format!("--crate-name {name} ")), "{log}");
    }
    assert!(!log.contains("--crate-name demo_crate "), "{log}");
}

#[test]
fn a_view_with_one_module_is_not_cut() {
    let workspace = Workspace::new();
    let args = [
        "check",
        "-p",
        "demo-crate",
        "--no-default-features",
        "--features",
    ];
    let output = workspace.knife("4", &[&args[..], &["a"]].concat()).fine();
    assert!(!output.stderr.contains("cargo-knife"), "{}", output.stderr);
    let output = workspace.knife("4", &[&args[..], &["b"]].concat()).fine();
    assert!(
        output.stderr.contains("demo_crate in 2 slices"),
        "{}",
        output.stderr
    );
}

#[test]
fn it_says_why_a_crate_cannot_be_cut() {
    let refused = |file: &str, from: &str, to: &str| {
        let workspace = Workspace::new();
        workspace.replace(file, from, to);
        let output = workspace.knife("4", &["check", "-p", "demo-crate"]);
        assert!(!output.ok);
        let mut lines = output.stderr.lines();
        lines
            .find_map(|line| line.strip_prefix("error: "))
            .unwrap_or_default()
            .to_string()
    };
    assert_eq!(
        refused("crate/root.rs", "pub mod b;", "pub mod b;\nfn f() {}"),
        "crate/root.rs:11: only a file with nothing but modules can be cut into slices"
    );
    assert_eq!(
        refused("crate/root.rs", "#[path = \"b/+.rs\"]\n", ""),
        "crate/root.rs:8: b needs a #[path] to be cut into slices"
    );
    assert_eq!(
        refused("crate/Cargo.toml", "c = [\"b\"]\nd", "c = [\"x\"]\nd"),
        "package.metadata.knife says that c uses x, which is no module of crate/root.rs"
    );
    assert_eq!(
        refused("crate/make.rs", "    println!(\"cargo::rustc-link-search=dependency={out}\");\n", ""),
        "the build script of demo_crate has to print \"cargo::rustc-link-search=dependency=\" and its OUT_DIR, where the slices go"
    );
}

#[test]
fn other_crates_build_as_they_do() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"plain\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        root.join("src/main.rs"),
        "fn main() {\n    println!(\"hello\");\n}\n",
    )
    .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-knife"));
    command
        .args(["knife", "run"])
        .env("CARGO", env!("CARGO"))
        .env_remove("RUSTC_WRAPPER");
    let output = run(command
        .current_dir(root)
        .env("CARGO_TARGET_DIR", Path::new("target")));
    assert_eq!(output.fine().stdout, "hello\n");
}
