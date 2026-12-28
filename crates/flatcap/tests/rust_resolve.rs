//! The Rust name-resolution rules, end to end over small Cargo workspaces. Every trap that could
//! produce a false positive has a case next to the error it resembles.

use std::fs;
use std::path::Path;
use std::process::Command;

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A workspace with an `app` crate to vary, a `rex-ui` member it may or may not depend on, and a
/// Cargo.lock that makes `serde`, `serde_json`, `log` and `tempfile` real crates.
struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let fixture = Fixture {
            dir: tempfile::tempdir().unwrap(),
        };
        fixture.write(
            "Cargo.toml",
            r#"[workspace]
members = ["app", "rex-ui"]

[workspace.package]
edition = "2021"

[workspace.dependencies]
rex-ui = { path = "rex-ui" }
serde = "1"
json = { package = "serde_json", version = "1" }
"#,
        );
        let mut lock = String::from("version = 4\n");
        for name in ["app", "rex-ui", "serde", "serde_json", "log", "tempfile"] {
            lock.push_str(&format!(
                "\n[[package]]\nname = \"{name}\"\nversion = \"1.0.0-fixture\"\n"
            ));
        }
        fixture.write("Cargo.lock", &lock);
        fixture.write(
            "rex-ui/Cargo.toml",
            "[package]\nname = \"rex-ui\"\nedition.workspace = true\n",
        );
        fixture.write("rex-ui/src/lib.rs", "pub struct View;\n");
        fixture.manifest("");
        fixture.lib("");
        fixture
    }

    fn write(&self, file: &str, text: &str) -> &Self {
        write(self.dir.path(), file, text);
        self
    }

    /// The app's Cargo.toml: its `[package]`, then `rest`.
    fn manifest(&self, rest: &str) -> &Self {
        self.write(
            "app/Cargo.toml",
            &format!("[package]\nname = \"app\"\nedition.workspace = true\n{rest}"),
        )
    }

    fn lib(&self, source: &str) -> &Self {
        self.write("app/src/lib.rs", source)
    }

    /// Findings as `file:line rule messageId`, with the workspace root left off.
    fn findings(&self) -> Vec<String> {
        let (_, json) = self.run(&["--rule", "rust-resolve", "--format", "json"]);
        let findings: serde_json::Value = serde_json::from_str(&json).unwrap();
        findings
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                let file = f["file"].as_str().unwrap();
                let file = file
                    .strip_prefix(self.dir.path().to_str().unwrap())
                    .unwrap_or(file)
                    .trim_start_matches('/');
                format!(
                    "{file}:{} {} {}",
                    f["line"],
                    f["ruleId"].as_str().unwrap().trim_start_matches("flatcap/"),
                    f["messageId"].as_str().unwrap()
                )
            })
            .collect()
    }

    /// Runs the check, and again with every file parsed in full: the first pass may only save time.
    fn run(&self, args: &[&str]) -> (i32, String) {
        let result = self.run_once(args);
        let thorough: Vec<&str> = args.iter().copied().chain(["--parse-all"]).collect();
        assert_eq!(
            result,
            self.run_once(&thorough),
            "the first pass hid a finding"
        );
        result
    }

    fn run_once(&self, args: &[&str]) -> (i32, String) {
        let output = Command::new(env!("CARGO_BIN_EXE_flatcap"))
            .arg("check")
            .args(["--cwd", self.dir.path().to_str().unwrap()])
            .args(args)
            // Library names of registry crates are read from here when present.
            .env("CARGO_HOME", self.dir.path().join(".cargo-home"))
            .output()
            .unwrap();
        (
            output.status.code().unwrap(),
            String::from_utf8(output.stdout).unwrap(),
        )
    }

    #[track_caller]
    fn clean(&self) {
        assert_eq!(self.findings(), Vec::<String>::new());
    }

    #[track_caller]
    fn reports(&self, expected: &[&str]) {
        assert_eq!(self.findings(), expected);
    }
}

fn lib_case(source: &str, expected: &[&str]) {
    let fixture = Fixture::new();
    fixture.lib(source);
    assert_eq!(fixture.findings(), expected, "source:\n{source}");
}

const UNDECLARED: &str = "app/src/lib.rs:1 no-undeclared-rust-crates undeclaredCrate";

mod undeclared_crates {
    use super::*;

    #[test]
    fn every_position_a_crate_name_can_appear_in() {
        for source in [
            "use serde::Serialize;",
            "use serde;",
            "use serde as s;",
            "use {serde::Serialize, std::fmt};",
            "use ::serde::Serialize;",
            "extern crate serde;",
            "fn f() { serde::helper(); }",
            "fn f() -> serde::Thing { todo!() }",
            "fn f(v: Vec<serde::Thing>) {}",
            "fn f(v: u8) { match v { serde::LIMIT => {}, _ => {} } }",
            "fn f<T: serde::Serialize>(t: T) {}",
            "fn f<T>(t: T) where T: serde::Serialize {}",
            "struct S; impl serde::Serialize for S {}",
            "fn f() { let _ = <u8 as serde::Serialize>::go; }",
            "#[serde::module] pub struct S;",
            "#[derive(Debug, serde::Serialize)] pub struct S;",
            "#[cfg_attr(unix, derive(serde::Serialize))] pub struct S;",
            "fn f() { serde::json!({}); }",
            "serde::declare!();",
            "pub struct S { field: serde::Value }",
            "pub const X: u8 = serde::MAX;",
        ] {
            lib_case(source, &[UNDECLARED]);
        }
    }

    #[test]
    fn a_workspace_member_that_is_not_declared() {
        lib_case("use rex_ui::View;", &[UNDECLARED]);
    }

    #[test]
    fn the_message_names_the_package_and_the_manifest() {
        let fixture = Fixture::new();
        fixture.lib("pub fn f() {}\nuse rex_ui::View;\n");
        let (code, text) = fixture.run(&["--rule", "rust-resolve"]);
        assert_eq!(code, 1);
        assert!(
            text.contains("app/src/lib.rs:2:5  flatcap/no-undeclared-rust-crates  `rex_ui` is a crate that app does not depend on: add rex-ui to [dependencies] in app/Cargo.toml."),
            "{text}"
        );
    }

    #[test]
    fn a_name_that_is_no_crate_at_all_is_left_to_rustc() {
        lib_case("fn f() { nonexistent::call(); }", &[]);
    }

    #[test]
    fn the_sysroot_and_path_keywords() {
        lib_case(
            "use std::fmt; use core::mem; extern crate alloc; use alloc::vec; mod m { use super::fmt; use self::inner::X; mod inner { pub struct X; } use crate::m; }\nfn f() { let _ = u8::MAX; let _ = str::len; }",
            &[],
        );
    }

    #[test]
    fn single_segment_paths_are_not_crate_references() {
        lib_case("fn f() { log(); serde; json!(); }", &[]);
    }

    #[test]
    fn associated_items_behind_a_qualified_self() {
        lib_case("fn f() { let _ = <Vec<u8>>::log; }", &[]);
    }

    #[test]
    fn tool_attributes() {
        lib_case(
            "#[rustfmt::skip] #[clippy::msrv = \"1.0\"] #[diagnostic::on_unimplemented(message = \"x\")] pub trait T {}",
            &[],
        );
    }

    #[test]
    fn a_crate_used_many_times_is_reported_once_per_file() {
        lib_case(
            "fn f() { serde::a(); }\nfn g() { serde::b(); }\nfn h() { serde::c(); }",
            &[UNDECLARED],
        );
    }

    #[test]
    fn modules_in_other_files_are_checked() {
        let fixture = Fixture::new();
        fixture
            .lib("mod nested;")
            .write("app/src/nested.rs", "mod deeper;")
            .write("app/src/nested/deeper.rs", "\nuse serde::Serialize;");
        fixture.reports(&["app/src/nested/deeper.rs:2 no-undeclared-rust-crates undeclaredCrate"]);
    }

    #[test]
    fn a_file_no_target_reaches_is_not_checked() {
        let fixture = Fixture::new();
        fixture.write("app/src/orphan.rs", "use serde::Serialize;");
        fixture.clean();
    }
}

mod declared_dependencies {
    use super::*;

    fn case(manifest: &str, source: &str, expected: &[&str]) {
        let fixture = Fixture::new();
        fixture.manifest(manifest).lib(source);
        assert_eq!(fixture.findings(), expected, "{manifest}\n{source}");
    }

    #[test]
    fn a_plain_dependency() {
        case(
            "[dependencies]\nserde = \"1\"",
            "use serde::Serialize;",
            &[],
        );
    }

    #[test]
    fn an_optional_dependency() {
        case(
            "[dependencies]\nserde = { version = \"1\", optional = true }",
            "#[cfg(feature = \"serde\")] use serde::Serialize;",
            &[],
        );
    }

    #[test]
    fn a_target_specific_dependency() {
        case(
            "[target.'cfg(windows)'.dependencies]\nserde = \"1\"",
            "use serde::Serialize;",
            &[],
        );
    }

    #[test]
    fn dashes_are_underscores_in_code() {
        case(
            "[dependencies]\nrex-ui.workspace = true",
            "use rex_ui::View;",
            &[],
        );
    }

    #[test]
    fn a_renamed_dependency_is_used_by_its_key() {
        case(
            "[dependencies]\nwire = { package = \"serde_json\", version = \"1\" }",
            "use wire::Value;",
            &[],
        );
    }

    #[test]
    fn a_renamed_dependency_is_not_usable_by_its_package_name() {
        case(
            "[dependencies]\nwire = { package = \"serde_json\", version = \"1\" }",
            "use serde_json::Value;",
            &[UNDECLARED],
        );
    }

    #[test]
    fn a_rename_inherited_from_the_workspace() {
        case(
            "[dependencies]\njson = { workspace = true }",
            "use json::Value;",
            &[],
        );
    }

    #[test]
    fn a_member_with_its_own_library_name() {
        let fixture = Fixture::new();
        fixture
            .write(
                "rex-ui/Cargo.toml",
                "[package]\nname = \"rex-ui\"\nedition.workspace = true\n[lib]\nname = \"ui\"\n",
            )
            .manifest("[dependencies]\nrex-ui.workspace = true")
            .lib("use ui::View;");
        fixture.clean();
        fixture.manifest("").lib("use ui::View;");
        fixture.reports(&[UNDECLARED]);
    }

    #[test]
    fn a_registry_package_with_its_own_library_name() {
        let fixture = Fixture::new();
        fixture
            .write(
                ".cargo-home/registry/src/index/serde_json-1.0.0-fixture/Cargo.toml",
                "[package]\nname = \"serde_json\"\n[lib]\nname = \"log\"\n",
            )
            .manifest("[dependencies]\nserde_json = \"1\"")
            .lib("use log::info;");
        fixture.clean();
    }

    #[test]
    fn a_fork_whose_library_name_cannot_be_read() {
        case("[dependencies]\nlog-ng = \"1\"", "use log::info;", &[]);
    }

    #[test]
    fn a_patched_package_with_its_own_library_name() {
        let fixture = Fixture::new();
        fixture
            .write(
                "Cargo.toml",
                "[workspace]\nmembers = [\"app\", \"rex-ui\"]\n[workspace.package]\nedition = \"2021\"\n[patch.crates-io]\nserde_json = { path = \"vendor/json\" }\n",
            )
            .write(
                "vendor/json/Cargo.toml",
                "[package]\nname = \"serde_json\"\n[lib]\nname = \"log\"\n",
            )
            .manifest("[dependencies]\nserde_json = \"1\"")
            .lib("use log::info;");
        fixture.clean();
    }

    #[test]
    fn edition_2015_paths_are_left_alone() {
        let fixture = Fixture::new();
        fixture
            .write("app/Cargo.toml", "[package]\nname = \"app\"\n")
            .lib("use serde::Serialize;");
        fixture.clean();
    }

    #[test]
    fn rustc_private_crates_come_from_the_sysroot() {
        lib_case(
            "#![feature(rustc_private)]\nextern crate serde;\nextern crate log;",
            &[],
        );
    }
}

mod dependency_kinds {
    use super::*;

    const DEV: &str = "[dev-dependencies]\ntempfile = \"3\"";

    fn fixture(manifest: &str, source: &str) -> Fixture {
        let fixture = Fixture::new();
        fixture.manifest(manifest).lib(source);
        fixture
    }

    #[test]
    fn a_dev_dependency_under_cfg_test() {
        fixture(
            DEV,
            "#[cfg(test)]\nmod tests {\n    use tempfile::tempdir;\n}",
        )
        .clean();
    }

    #[test]
    fn a_dev_dependency_in_a_test_function() {
        fixture(DEV, "#[test]\nfn t() { tempfile::tempdir(); }").clean();
    }

    #[test]
    fn a_dev_dependency_in_a_file_declared_under_cfg_test() {
        let fixture = fixture(DEV, "#[cfg(test)]\nmod support;");
        fixture.write("app/src/support.rs", "use tempfile::tempdir;");
        fixture.clean();
    }

    #[test]
    fn a_dev_dependency_behind_an_inner_cfg_test() {
        let fixture = fixture(DEV, "mod support;");
        fixture.write(
            "app/src/support.rs",
            "#![cfg(test)]\nuse tempfile::tempdir;",
        );
        fixture.clean();
    }

    #[test]
    fn a_dev_dependency_under_cfg_any_test() {
        fixture(
            &format!("[features]\ntesting = []\n{DEV}"),
            "#[cfg(any(test, feature = \"testing\"))]\nuse tempfile::tempdir;",
        )
        .clean();
    }

    #[test]
    fn a_dev_dependency_in_cfg_attr_test() {
        fixture(
            "[dev-dependencies]\nserde = \"1\"",
            "#[cfg_attr(test, derive(serde::Serialize))]\npub struct S;",
        )
        .clean();
    }

    #[test]
    fn a_dev_dependency_outside_tests() {
        fixture(DEV, "use tempfile::tempdir;")
            .reports(&["app/src/lib.rs:1 no-undeclared-rust-crates devOnlyCrate"]);
    }

    #[test]
    fn a_dev_dependency_under_cfg_not_test() {
        fixture(DEV, "#[cfg(not(test))] use tempfile::tempdir;")
            .reports(&["app/src/lib.rs:1 no-undeclared-rust-crates devOnlyCrate"]);
    }

    #[test]
    fn an_undeclared_crate_inside_tests() {
        let fixture = fixture("", "#[cfg(test)]\nmod tests { use tempfile::tempdir; }");
        let (_, text) = fixture.run(&["--rule", "rust-resolve"]);
        assert!(
            text.contains("add tempfile to [dev-dependencies]"),
            "{text}"
        );
    }

    #[test]
    fn integration_tests_benches_and_examples_get_dev_dependencies() {
        let fixture = fixture(DEV, "");
        for folder in ["tests", "benches", "examples"] {
            fixture.write(
                &format!("app/{folder}/a.rs"),
                "use tempfile::tempdir;\nuse app as _;\nfn main() {}",
            );
        }
        fixture.clean();
        fixture.write("app/tests/a.rs", "use serde::Serialize;");
        fixture.reports(&["app/tests/a.rs:1 no-undeclared-rust-crates undeclaredCrate"]);
    }

    #[test]
    fn a_test_target_declared_by_path() {
        let fixture = fixture(
            &format!("[[test]]\nname = \"smoke\"\npath = \"__tests__/smoke.rs\"\n{DEV}"),
            "",
        );
        fixture.write(
            "app/__tests__/smoke.rs",
            "use tempfile::tempdir;\nuse serde::Serialize;",
        );
        fixture.reports(&["app/__tests__/smoke.rs:2 no-undeclared-rust-crates undeclaredCrate"]);
    }

    #[test]
    fn a_build_script_uses_build_dependencies() {
        let fixture = fixture("[build-dependencies]\nserde = \"1\"", "");
        fixture.write("app/build.rs", "use serde::Serialize;\nfn main() {}");
        fixture.clean();
    }

    #[test]
    fn a_build_script_cannot_use_normal_dependencies() {
        let fixture = fixture("[dependencies]\nserde = \"1\"", "");
        fixture.write("app/build.rs", "use serde::Serialize;\nfn main() {}");
        fixture.reports(&["app/build.rs:1 no-undeclared-rust-crates undeclaredBuildCrate"]);
    }

    #[test]
    fn a_library_cannot_use_build_dependencies() {
        fixture(
            "[build-dependencies]\nserde = \"1\"",
            "use serde::Serialize;",
        )
        .reports(&["app/src/lib.rs:1 no-undeclared-rust-crates buildOnlyCrate"]);
    }

    #[test]
    fn cfg_test_code_in_a_build_script_is_never_compiled() {
        let fixture = fixture(DEV, "");
        fixture.write(
            "app/build.rs",
            "fn main() {}\n#[cfg(test)]\nmod tests { use tempfile::tempdir; }",
        );
        fixture.clean();
    }

    #[test]
    fn a_file_shared_with_a_build_script_is_checked_as_both() {
        let fixture = fixture("[dependencies]\nserde = \"1\"", "mod shared;");
        fixture
            .write("app/src/shared.rs", "use serde::Serialize;")
            .write(
                "app/build.rs",
                "#[path = \"src/shared.rs\"]\nmod shared;\nfn main() {}",
            );
        fixture.reports(&["app/src/shared.rs:1 no-undeclared-rust-crates undeclaredBuildCrate"]);
    }

    #[test]
    fn a_binary_uses_its_own_library() {
        let fixture = fixture("", "");
        fixture
            .write("app/src/main.rs", "fn main() { app::run(); }")
            .write("app/src/bin/tool.rs", "fn main() { app::run(); }");
        fixture.clean();
    }

    #[test]
    fn a_library_cannot_use_its_own_name() {
        lib_case(
            "use app::thing;",
            &["app/src/lib.rs:1 no-undeclared-rust-crates ownCrateName"],
        );
        lib_case(
            "extern crate self as app;\nuse app::thing;\npub fn thing() {}",
            &[],
        );
    }
}

mod shadowing {
    use super::*;

    #[test]
    fn a_local_module_with_a_crates_name() {
        lib_case("mod serde { pub fn go() {} }\nfn f() { serde::go(); }", &[]);
    }

    #[test]
    fn a_local_module_in_a_file() {
        let fixture = Fixture::new();
        fixture
            .lib("mod log;\nuse log::info;")
            .write("app/src/log.rs", "pub fn info() {}");
        fixture.clean();
    }

    #[test]
    fn a_module_of_the_parent_is_not_in_scope_in_a_child() {
        lib_case(
            "mod log {}\nmod child { fn f() { log::info(); } }",
            &["app/src/lib.rs:2 no-undeclared-rust-crates undeclaredCrate"],
        );
    }

    #[test]
    fn items() {
        for item in [
            "struct serde;",
            "enum serde {}",
            "trait serde {}",
            "type serde = u8;",
            "union serde { a: u8 }",
            "fn serde() {}",
            "const serde: u8 = 0;",
            "static serde: u8 = 0;",
            "extern crate core as serde;",
        ] {
            lib_case(&format!("{item}\nfn f() {{ serde::go(); }}"), &[]);
        }
    }

    #[test]
    fn an_import_alias() {
        lib_case("use std::fmt as serde;\nfn f(_: serde::Result) {}", &[]);
        lib_case(
            "mod m { pub mod serde {} }\nuse m::serde;\nuse serde::go;",
            &[],
        );
        lib_case(
            "mod m {}\nuse crate::m as log;\nuse log::info;",
            &[
            // `m` is empty, but the alias is what `log` means here.
        ],
        );
    }

    #[test]
    fn importing_the_crate_by_name_does_not_hide_it() {
        lib_case(
            "use serde::{self, Serialize};\nfn f() { serde::go(); }",
            &[UNDECLARED],
        );
    }

    #[test]
    fn an_alias_in_the_root_is_not_in_scope_in_a_child() {
        let fixture = Fixture::new();
        fixture
            .manifest("[dependencies]\nrex-ui.workspace = true")
            .lib("use rex_ui as log;\nmod child;\nuse log::View;")
            .write("app/src/child.rs", "fn f() { log::info(); }");
        fixture.reports(&["app/src/child.rs:1 no-undeclared-rust-crates undeclaredCrate"]);
    }

    #[test]
    fn an_extern_crate_alias_in_the_root_is_in_scope_everywhere() {
        lib_case(
            "extern crate core as log;\nmod child { fn f() { log::mem::drop(1); } }",
            &[],
        );
    }

    #[test]
    fn a_local_macro() {
        lib_case(
            "macro_rules! log { () => {} }\npub(crate) use log as trace;\nfn f() { log!(); }",
            &[],
        );
    }

    #[test]
    fn a_macro_from_another_module_imported_by_name() {
        lib_case(
            "#[macro_use]\nmod macros { #[macro_export] macro_rules! log { () => {} } }\npub use log as record;",
            &[],
        );
    }

    #[test]
    fn a_macro_call_that_mentions_the_name_may_declare_it() {
        lib_case("declare_modules! { log }\nfn f() { log::info(); }", &[]);
    }

    #[test]
    fn a_local_macro_whose_body_mentions_the_name_may_declare_it() {
        lib_case(
            "macro_rules! setup { () => { mod log { pub fn info() {} } } }\nsetup!();\nfn f() { log::info(); }",
            &[],
        );
    }

    #[test]
    fn included_code_may_declare_anything() {
        lib_case(
            "include!(concat!(env!(\"OUT_DIR\"), \"/generated.rs\"));\nfn f() { log::info(); }",
            &[],
        );
    }

    #[test]
    fn generic_parameters() {
        lib_case("fn f<log: Default>() { log::default(); }", &[]);
        lib_case(
            "struct S<log>(log);\nimpl<log: Default> S<log> { fn f() { log::default(); } }",
            &[],
        );
    }

    #[test]
    fn bindings() {
        lib_case("fn f() { let log = 1; log::info(); }", &[]);
        lib_case("fn f(log: u8) { log::info(); }", &[]);
        lib_case(
            "fn f() { let log = 1; }\nfn g() { log::info(); }",
            &["app/src/lib.rs:2 no-undeclared-rust-crates undeclaredCrate"],
        );
    }

    #[test]
    fn items_and_imports_inside_a_block() {
        lib_case("fn f() { mod log { pub fn info() {} } log::info(); }", &[]);
        lib_case("fn f() { use std::fmt as log; let _: log::Result; }", &[]);
        lib_case("fn f() { use std::sync::*; log::info(); }", &[]);
    }
}

mod glob_imports {
    use super::*;

    #[test]
    fn from_a_local_module_that_has_the_name() {
        lib_case(
            "mod prelude { pub mod log {} }\nuse prelude::*;\nfn f() { log::info(); }",
            &[],
        );
    }

    #[test]
    fn from_a_local_module_that_does_not() {
        lib_case(
            "mod prelude { pub struct A; }\nuse prelude::*;\nfn f() { log::info(); }",
            &["app/src/lib.rs:3 no-undeclared-rust-crates undeclaredCrate"],
        );
    }

    #[test]
    fn super_glob_sees_the_parents_private_imports() {
        lib_case(
            "use std::fmt as log;\n#[cfg(test)]\nmod tests { use super::*; fn f(_: log::Result) {} }",
            &[],
        );
    }

    #[test]
    fn from_another_member_that_re_exports_the_name() {
        let fixture = Fixture::new();
        fixture
            .manifest("[dependencies]\nrex-ui.workspace = true")
            .write("rex-ui/src/lib.rs", "pub mod prelude { pub mod log {} }")
            .lib("use rex_ui::prelude::*;\nfn f() { log::info(); }");
        fixture.clean();
    }

    #[test]
    fn from_another_member_that_only_has_it_privately() {
        let fixture = Fixture::new();
        fixture
            .manifest("[dependencies]\nrex-ui.workspace = true")
            .write("rex-ui/src/lib.rs", "pub mod layout;")
            .write("rex-ui/src/layout.rs", "mod log {}\npub struct Row;")
            .lib("use rex_ui::layout::*;\nfn f() { log::info(); }");
        fixture.reports(&["app/src/lib.rs:2 no-undeclared-rust-crates undeclaredCrate"]);
    }

    #[test]
    fn from_a_crate_whose_contents_are_unknown() {
        let fixture = Fixture::new();
        fixture
            .manifest("[dependencies]\nserde = \"1\"")
            .lib("use serde::prelude::*;\nfn f() { log::info(); }");
        fixture.clean();
    }

    #[test]
    fn of_an_enum() {
        lib_case(
            "enum E { A, B }\nuse E::*;\nfn f() { log::info(); }",
            &["app/src/lib.rs:3 no-undeclared-rust-crates undeclaredCrate"],
        );
    }

    #[test]
    fn of_a_std_prelude() {
        lib_case(
            "use std::io::prelude::*;\nfn f() { log::info(); }",
            &["app/src/lib.rs:2 no-undeclared-rust-crates undeclaredCrate"],
        );
    }

    #[test]
    fn that_form_a_cycle() {
        lib_case(
            "mod a { pub use crate::b::*; }\nmod b { pub use crate::a::*; }\nuse a::*;\nfn f() { log::info(); }",
            &["app/src/lib.rs:4 no-undeclared-rust-crates undeclaredCrate"],
        );
    }
}

mod cfg {
    use super::*;

    #[test]
    fn code_behind_a_feature_the_package_does_not_have_is_never_compiled() {
        lib_case("#[cfg(feature = \"nope\")] use serde::Serialize;", &[]);
    }

    #[test]
    fn code_behind_a_declared_feature_is() {
        let fixture = Fixture::new();
        fixture
            .manifest("[features]\nextra = []")
            .lib("#[cfg(feature = \"extra\")] use serde::Serialize;");
        fixture.reports(&[UNDECLARED]);
    }

    #[test]
    fn code_behind_a_platform_is() {
        lib_case(
            "#[cfg(target_os = \"android\")] use serde::Serialize;",
            &[UNDECLARED],
        );
    }

    #[test]
    fn code_behind_a_custom_cfg_is_left_alone() {
        lib_case("#[cfg(loom)] use serde::Serialize;", &[]);
        lib_case("#[cfg(any())] use serde::Serialize;", &[]);
    }

    #[test]
    fn statements_and_expressions() {
        lib_case("fn f() { #[cfg(loom)] serde::go(); }", &[]);
        lib_case("fn f() { #[cfg(loom)] let _ = serde::GO; }", &[]);
    }

    #[test]
    fn a_file_behind_a_dead_cfg_is_not_read() {
        let fixture = Fixture::new();
        fixture
            .lib("#[cfg(loom)] mod model;")
            .write("app/src/model.rs", "use serde::Serialize;");
        fixture.clean();
    }
}

mod unresolved_crate_paths {
    use super::*;

    const UNRESOLVED: &str = "app/src/lib.rs:1 no-unresolved-rust-paths unresolvedCratePath";

    #[test]
    fn nothing_of_that_name_at_the_root() {
        for source in [
            "use crate::missing::Thing;",
            "use crate::missing;",
            "use crate::{here, missing::Thing}; mod here {}",
            "fn f() { crate::missing::go(); }",
            "fn f() { crate::missing!(); }",
            "fn f(_: crate::Missing) {}",
        ] {
            lib_case(source, &[UNRESOLVED]);
        }
    }

    #[test]
    fn from_a_module_in_another_file() {
        let fixture = Fixture::new();
        fixture
            .lib("mod tick;")
            .write("app/src/tick.rs", "\n\nuse crate::frame::Frame;");
        fixture.reports(&["app/src/tick.rs:3 no-unresolved-rust-paths unresolvedCratePath"]);
    }

    #[test]
    fn whatever_the_root_declares() {
        for root in [
            "mod here;",
            "pub mod here {}",
            "struct here;",
            "fn here() {}",
            "use std::fmt as here;",
            "pub use std::fmt as here;",
            "extern crate core as here;",
            "macro_rules! here { () => {} }",
            "#[cfg(windows)] mod here {}",
            "mod m { #[macro_export] macro_rules! here { () => {} } }",
            "extern \"C\" { fn here(); }",
        ] {
            let fixture = Fixture::new();
            fixture
                .lib(&format!("{root}\nmod user {{ use crate::here; }}"))
                .write("app/src/here.rs", "");
            assert_eq!(fixture.findings(), Vec::<String>::new(), "{root}");
        }
    }

    #[test]
    fn a_glob_re_export_that_has_it() {
        lib_case(
            "mod inner { pub mod here {} }\npub use inner::*;\nuse crate::here;",
            &[],
        );
        lib_case(
            "enum E { Here }\nuse E::*;\nfn f() { let _ = crate::Here; }",
            &[],
        );
    }

    #[test]
    fn a_glob_re_export_that_provably_does_not() {
        lib_case(
            "mod inner { pub struct A; }\npub use inner::*;\nuse crate::missing;",
            &["app/src/lib.rs:3 no-unresolved-rust-paths unresolvedCratePath"],
        );
    }

    #[test]
    fn a_glob_re_export_of_unknown_contents() {
        let fixture = Fixture::new();
        fixture
            .manifest("[dependencies]\nserde = \"1\"")
            .lib("pub use serde::*;\nuse crate::anything;");
        fixture.clean();
    }

    #[test]
    fn a_glob_re_export_of_another_member() {
        let fixture = Fixture::new();
        fixture
            .manifest("[dependencies]\nrex-ui.workspace = true")
            .lib("pub use rex_ui::*;\nfn f(_: crate::View, _: crate::Nope) {}");
        fixture.reports(&["app/src/lib.rs:2 no-unresolved-rust-paths unresolvedCratePath"]);
    }

    #[test]
    fn a_root_macro_that_can_add_items() {
        lib_case(
            "cfg_if::cfg_if! { if #[cfg(unix)] { pub use unix::*; } }\nuse crate::pid_t;",
            &[],
        );
        lib_case("bundle! { mod generated; }\nuse crate::anything;", &[]);
        lib_case("declare!(thing);\nuse crate::thing;", &[]);
        lib_case("uniffi::setup_scaffolding!();\nuse crate::UniFfiTag;", &[]);
        lib_case("include!(\"generated.rs\");\nuse crate::anything;", &[]);
    }

    #[test]
    fn a_root_macro_that_provably_does_not() {
        lib_case(
            "thread_local! { static N: u8 = 0; }\nuse crate::missing;",
            &["app/src/lib.rs:2 no-unresolved-rust-paths unresolvedCratePath"],
        );
    }

    #[test]
    fn a_root_attribute_macro_that_can_add_the_name() {
        lib_case(
            "#[bridge(module = ffi)] pub struct S;\nuse crate::ffi;",
            &[],
        );
        lib_case("#[bridge] pub struct S;\nuse crate::SMock;", &[]);
    }

    #[test]
    fn a_root_attribute_macro_that_provably_does_not() {
        lib_case(
            "#[bridge] pub struct S;\nuse crate::missing;",
            &["app/src/lib.rs:2 no-unresolved-rust-paths unresolvedCratePath"],
        );
    }

    #[test]
    fn a_root_that_does_not_parse() {
        let fixture = Fixture::new();
        fixture.lib("fn broken( {");
        fixture.clean();
    }

    #[test]
    fn crate_is_the_root_of_the_target_being_built() {
        let fixture = Fixture::new();
        fixture.lib("pub mod only_in_the_library {}").write(
            "app/src/main.rs",
            "use crate::only_in_the_library;\nfn main() {}",
        );
        fixture.reports(&["app/src/main.rs:1 no-unresolved-rust-paths unresolvedCratePath"]);
    }
}

mod missing_module_files {
    use super::*;

    const MISSING: &str = "no-missing-rust-modules missingModuleFile";

    fn case(files: &[(&str, &str)], expected: &[&str]) {
        let fixture = Fixture::new();
        for (file, text) in files {
            fixture.write(file, text);
        }
        let expected: Vec<String> = expected
            .iter()
            .map(|at| format!("{at} {MISSING}"))
            .collect();
        assert_eq!(fixture.findings(), expected, "{files:?}");
    }

    #[test]
    fn no_file() {
        case(&[("app/src/lib.rs", "mod gone;")], &["app/src/lib.rs:1"]);
    }

    #[test]
    fn name_rs() {
        case(&[("app/src/lib.rs", "mod a;"), ("app/src/a.rs", "")], &[]);
    }

    #[test]
    fn name_mod_rs() {
        case(
            &[("app/src/lib.rs", "mod a;"), ("app/src/a/mod.rs", "")],
            &[],
        );
    }

    #[test]
    fn raw_identifier() {
        case(
            &[("app/src/lib.rs", "mod r#type;"), ("app/src/type.rs", "")],
            &[],
        );
    }

    #[test]
    fn a_child_of_a_file_module_is_under_its_stem() {
        case(
            &[
                ("app/src/lib.rs", "mod a;"),
                ("app/src/a.rs", "mod b;"),
                ("app/src/a/b.rs", ""),
            ],
            &[],
        );
        case(
            &[
                ("app/src/lib.rs", "mod a;"),
                ("app/src/a.rs", "mod b;"),
                ("app/src/b.rs", ""),
            ],
            &["app/src/a.rs:1"],
        );
    }

    #[test]
    fn a_child_of_mod_rs_is_beside_it() {
        case(
            &[
                ("app/src/lib.rs", "mod a;"),
                ("app/src/a/mod.rs", "mod b;"),
                ("app/src/a/b.rs", ""),
            ],
            &[],
        );
    }

    #[test]
    fn a_child_of_an_inline_module() {
        case(
            &[
                ("app/src/lib.rs", "mod outer { mod b; }"),
                ("app/src/outer/b.rs", ""),
            ],
            &[],
        );
    }

    #[test]
    fn path_attribute() {
        case(
            &[
                ("app/src/lib.rs", "#[path = \"../shared/a.rs\"]\nmod a;"),
                ("app/shared/a.rs", ""),
            ],
            &[],
        );
        case(
            &[
                ("app/src/lib.rs", "#[path = \"elsewhere.rs\"]\nmod a;"),
                ("app/src/a.rs", ""),
            ],
            &["app/src/lib.rs:2"],
        );
    }

    #[test]
    fn a_child_of_a_path_module_is_beside_it() {
        case(
            &[
                ("app/src/lib.rs", "#[path = \"impls/unix.rs\"]\nmod imp;"),
                ("app/src/impls/unix.rs", "mod detail;"),
                ("app/src/impls/detail.rs", ""),
            ],
            &[],
        );
    }

    #[test]
    fn path_attribute_inside_an_inline_module() {
        case(
            &[
                ("app/src/lib.rs", "mod outer { #[path = \"x.rs\"] mod b; }"),
                ("app/src/outer/x.rs", ""),
            ],
            &[],
        );
    }

    #[test]
    fn path_attribute_on_an_inline_module() {
        case(
            &[
                (
                    "app/src/lib.rs",
                    "#[path = \"platform\"]\nmod outer { mod b; }",
                ),
                ("app/src/platform/b.rs", ""),
            ],
            &[],
        );
    }

    #[test]
    fn conditional_path_attribute() {
        case(
            &[
                (
                    "app/src/lib.rs",
                    "#[cfg_attr(unix, path = \"unix.rs\")]\nmod imp;",
                ),
                ("app/src/unix.rs", ""),
            ],
            &[],
        );
    }

    #[test]
    fn a_module_that_is_never_compiled_needs_no_file() {
        case(
            &[("app/src/lib.rs", "#[cfg(feature = \"nope\")] mod gone;")],
            &[],
        );
    }

    #[test]
    fn a_module_a_platform_compiles_does() {
        case(
            &[(
                "app/src/lib.rs",
                "#[cfg(target_os = \"android\")] mod gone;",
            )],
            &["app/src/lib.rs:1"],
        );
    }

    #[test]
    fn a_generated_module_that_git_ignores() {
        case(
            &[
                ("app/src/lib.rs", "mod bindings;"),
                (".gitignore", "bindings.rs\nbindings/\n"),
            ],
            &[],
        );
    }
}

mod unresolved_dependencies {
    use super::*;

    const RULE: &str = "no-unresolved-rust-dependencies";

    #[test]
    fn inherited_without_a_workspace_entry() {
        let fixture = Fixture::new();
        fixture.manifest("[dependencies]\nserde.workspace = true\nrex.workspace = true\n");
        fixture.reports(&[&format!(
            "app/Cargo.toml:6 {RULE} missingWorkspaceDependency"
        )]);
    }

    #[test]
    fn inherited_in_every_kind_of_table() {
        for table in [
            "dependencies",
            "dev-dependencies",
            "build-dependencies",
            "target.'cfg(unix)'.dependencies",
        ] {
            let fixture = Fixture::new();
            fixture.manifest(&format!("[{table}]\nrex = {{ workspace = true }}\n"));
            fixture.reports(&[&format!(
                "app/Cargo.toml:5 {RULE} missingWorkspaceDependency"
            )]);
        }
    }

    #[test]
    fn a_path_with_no_manifest() {
        let fixture = Fixture::new();
        fixture.manifest("[dependencies]\ngone = { path = \"../gone\" }\n");
        fixture.reports(&[&format!("app/Cargo.toml:5 {RULE} missingDependencyPath")]);
    }

    #[test]
    fn a_path_to_a_package_with_another_name() {
        let fixture = Fixture::new();
        fixture.manifest("[dependencies]\nui = { path = \"../rex-ui\" }\n");
        fixture.reports(&[&format!("app/Cargo.toml:5 {RULE} wrongDependencyName")]);
        fixture.manifest("[dependencies]\nui = { package = \"rex-ui\", path = \"../rex-ui\" }\n");
        fixture.clean();
    }

    #[test]
    fn an_inherited_path_is_reported_where_it_is_written() {
        let fixture = Fixture::new();
        fixture
            .write(
                "Cargo.toml",
                "[workspace]\nmembers = [\"app\"]\n[workspace.package]\nedition = \"2021\"\n[workspace.dependencies]\nmoved = { path = \"crates/moved\" }\n",
            )
            .manifest("[dependencies]\nmoved.workspace = true\n");
        fixture.reports(&[&format!("Cargo.toml:6 {RULE} missingDependencyPath")]);
    }

    #[test]
    fn cargo_never_resolves_an_entry_no_member_inherits() {
        let fixture = Fixture::new();
        fixture.write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"app\"]\n[workspace.package]\nedition = \"2021\"\n[workspace.dependencies]\nunused = { path = \"crates/gone\" }\n",
        );
        fixture.clean();
    }

    #[test]
    fn a_generated_crate_that_git_ignores() {
        let fixture = Fixture::new();
        fixture
            .manifest("[dependencies]\nlink = { path = \"../.link\" }\n")
            .write(".gitignore", ".link/\n");
        fixture.clean();
    }

    #[test]
    fn a_member_that_does_not_exist() {
        let fixture = Fixture::new();
        fixture.write(
            "Cargo.toml",
            "[workspace]\nmembers = [\n  \"app\",\n  \"deleted\",\n]\n[workspace.package]\nedition = \"2021\"\n",
        );
        fixture.reports(&[&format!("Cargo.toml:4 {RULE} missingWorkspaceMember")]);
    }

    #[test]
    fn member_globs() {
        let fixture = Fixture::new();
        fixture
            .write(
                "Cargo.toml",
                "[workspace]\nmembers = [\"app\", \"crates/*\"]\n[workspace.package]\nedition = \"2021\"\n",
            )
            .write(
                "crates/one/Cargo.toml",
                "[package]\nname = \"one\"\nedition = \"2021\"\n",
            )
            .write("crates/one/src/lib.rs", "use serde::Serialize;");
        fixture.reports(&["crates/one/src/lib.rs:1 no-undeclared-rust-crates undeclaredCrate"]);
    }

    #[test]
    fn a_standalone_workspace_is_checked_against_itself() {
        let fixture = Fixture::new();
        fixture
            .write(
                "Cargo.toml",
                "[workspace]\nmembers = [\"app\"]\nexclude = [\"tool\"]\n[workspace.package]\nedition = \"2021\"\n",
            )
            .write(
                "tool/Cargo.toml",
                "[workspace]\n[package]\nname = \"tool\"\nedition = \"2021\"\n[dependencies]\nrex.workspace = true\n",
            );
        fixture.reports(&[&format!(
            "tool/Cargo.toml:6 {RULE} missingWorkspaceDependency"
        )]);
    }
}

mod command_line {
    use super::*;

    #[test]
    fn rust_rules_run_by_default_beside_the_file_rules() {
        let fixture = Fixture::new();
        fixture.lib("use serde::Serialize;");
        let (code, text) = fixture.run(&[]);
        assert_eq!(code, 1);
        assert!(text.contains("flatcap/no-undeclared-rust-crates"), "{text}");
    }

    #[test]
    fn one_rule_can_be_selected() {
        let fixture = Fixture::new();
        fixture.lib("use serde::Serialize;\nmod gone;");
        let (code, text) = fixture.run(&["--rule", "flatcap/no-missing-rust-modules"]);
        assert_eq!(code, 1);
        assert!(text.contains("no-missing-rust-modules"), "{text}");
        assert!(!text.contains("no-undeclared-rust-crates"), "{text}");
    }

    #[test]
    fn selecting_only_file_rules_leaves_rust_out() {
        let fixture = Fixture::new();
        fixture.lib("use serde::Serialize;");
        let (_, text) = fixture.run(&["--rule", "no-relative-imports"]);
        assert!(!text.contains("rust"), "{text}");
    }

    #[test]
    fn an_unknown_rule_is_a_usage_error() {
        let (code, _) = Fixture::new().run(&["--rule", "no-such-rule"]);
        assert_eq!(code, 2);
    }

    #[test]
    fn a_path_limits_the_crates_that_are_reported() {
        let fixture = Fixture::new();
        fixture
            .lib("use serde::Serialize;")
            .write("rex-ui/src/lib.rs", "use log::info;");
        let (code, text) = fixture.run(&["--rule", "rust-resolve", "rex-ui"]);
        assert_eq!(code, 1);
        assert!(text.contains("rex-ui/src/lib.rs"), "{text}");
        assert!(!text.contains("app/src/lib.rs"), "{text}");
    }

    #[test]
    fn positions_count_from_the_start_of_the_file() {
        let fixture = Fixture::new();
        fixture.lib("\u{feff}//! Überschrift.\n\n    use serde::Serialize;\n");
        let (_, text) = fixture.run(&["--rule", "rust-resolve"]);
        assert!(text.contains("app/src/lib.rs:3:9 "), "{text}");
    }
}

mod what_a_build_compiles {
    use super::*;

    fn count(source: &str, args: &[&str]) -> usize {
        let fixture = Fixture::new();
        fixture.lib(source);
        let mut all = vec!["--rule", "rust-resolve", "--format", "json"];
        all.extend(args);
        let (_, json) = fixture.run(&all);
        let findings: serde_json::Value = serde_json::from_str(&json).unwrap();
        findings.as_array().unwrap().len()
    }

    #[test]
    fn code_for_another_platform() {
        let windows = "#[cfg(windows)] use serde::Serialize;";
        assert_eq!(count(windows, &[]), 1);
        assert_eq!(count(windows, &["--target", "x86_64-pc-windows-msvc"]), 1);
        assert_eq!(count(windows, &["--target", "aarch64-linux-android"]), 0);
        let android = "#[cfg(target_os = \"android\")] use serde::Serialize;";
        assert_eq!(count(android, &["--target", "aarch64-linux-android"]), 1);
        assert_eq!(count(android, &["--target", "aarch64-apple-darwin"]), 0);
        let arch = "#[cfg(target_arch = \"x86_64\")] mod gone;";
        assert_eq!(count(arch, &["--target", "aarch64-linux-android"]), 0);
    }

    #[test]
    fn code_for_webassembly() {
        let on = |predicate: &str, target: &str| {
            let source = format!("#[cfg({predicate})] use serde::Serialize;");
            count(&source, &["--target", target])
        };
        let page = "wasm32-unknown-unknown";
        for predicate in [
            r#"target_arch = "wasm32""#,
            r#"target_family = "wasm""#,
            r#"target_os = "unknown""#,
            "not(unix)",
        ] {
            assert_eq!(on(predicate, page), 1, "{predicate}");
        }
        for predicate in [
            r#"not(target_arch = "wasm32")"#,
            r#"not(target_family = "wasm")"#,
            r#"target_os = "macos""#,
            "unix",
            "windows",
        ] {
            assert_eq!(on(predicate, page), 0, "{predicate}");
        }
        assert_eq!(on(r#"target_os = "wasi""#, "wasm32-wasip1"), 1);
        assert_eq!(on("unix", "wasm32-wasip1"), 0);
        // Emscripten is of both families.
        for predicate in ["unix", r#"target_family = "wasm""#] {
            assert_eq!(on(predicate, "wasm32-unknown-emscripten"), 1, "{predicate}");
        }
        assert_eq!(on(r#"target_family = "wasm""#, "aarch64-linux-android"), 0);
    }

    #[test]
    fn predicates_a_triple_does_not_decide() {
        let source = "#[cfg(target_env = \"musl\")] use serde::Serialize;";
        assert_eq!(count(source, &["--target", "x86_64-unknown-linux-gnu"]), 1);
    }

    #[test]
    fn build_scripts_run_on_the_host() {
        let fixture = Fixture::new();
        fixture.write(
            "app/build.rs",
            "#[cfg(windows)] use serde::Serialize;\nfn main() {}",
        );
        let (code, _) = fixture.run(&[
            "--rule",
            "rust-resolve",
            "--target",
            "aarch64-linux-android",
        ]);
        assert_eq!(code, 1);
    }

    #[test]
    fn tests() {
        let source = "#[cfg(test)] mod tests { use serde::Serialize; }";
        assert_eq!(count(source, &[]), 1);
        assert_eq!(count(source, &["--no-tests"]), 0);
        assert_eq!(count("#[cfg(test)] mod gone;", &["--no-tests"]), 0);
        assert_eq!(
            count("#[cfg(not(test))] use serde::Serialize;", &["--no-tests"]),
            1
        );
    }

    #[test]
    fn test_targets() {
        let fixture = Fixture::new();
        fixture.write("app/tests/a.rs", "use serde::Serialize;");
        let (code, _) = fixture.run(&["--rule", "rust-resolve", "--no-tests"]);
        assert_eq!(code, 0);
    }

    #[test]
    fn an_unknown_target() {
        let (code, _) = Fixture::new().run(&["--target", "pdp11"]);
        assert_eq!(code, 2);
    }
}

mod custom_entry_paths {
    use super::*;

    #[test]
    fn root_plus_rs_resolves_siblings_path_attrs_and_reports_errors() {
        let fixture = Fixture::new();
        fs::remove_file(fixture.dir.path().join("app/src/lib.rs")).unwrap();
        fixture.manifest(
            r#"
[lib]
path = "+.rs"

[[bin]]
name = "cli"
path = "_cli.rs"
"#,
        );
        fixture.write(
            "app/+.rs",
            r#"mod foo;
#[path = "__tests__/unit.rs"]
mod unit_tests;
pub fn present() {}
"#,
        );
        fixture.write("app/foo.rs", "pub fn ok() { crate::present(); }\n");
        fixture.write("app/__tests__/unit.rs", "pub fn check() {}\n");
        fixture.write(
            "app/_cli.rs",
            "mod cli_helper;\nfn main() { cli_helper::run(); app::present(); }\n",
        );
        fixture.write("app/cli_helper.rs", "pub fn run() {}\n");
        fixture.reports(&[]);

        // Missing sibling module, unresolved crate path, and undeclared external crate in +.rs and _cli.rs.
        fixture.write(
            "app/+.rs",
            r#"mod foo;
mod gone;
#[path = "__tests__/unit.rs"]
mod unit_tests;
pub fn present() {}
pub fn broken() {
    crate::missing();
    let _ = serde::Serialize;
}
"#,
        );
        fixture.write(
            "app/_cli.rs",
            "mod missing_cli_mod;\nfn main() { let _ = log::info; }\n",
        );
        fixture.reports(&[
            "app/+.rs:2 no-missing-rust-modules missingModuleFile",
            "app/+.rs:7 no-unresolved-rust-paths unresolvedCratePath",
            "app/+.rs:8 no-undeclared-rust-crates undeclaredCrate",
            "app/_cli.rs:1 no-missing-rust-modules missingModuleFile",
            "app/_cli.rs:2 no-undeclared-rust-crates undeclaredCrate",
        ]);
    }
}

/// What the first pass concludes without parsing in full; `run` holds it to the full parse.
mod first_pass {
    use super::*;

    const MISSING: &str = "app/src/lib.rs:1 no-unresolved-rust-paths unresolvedCratePath";

    #[test]
    fn a_macro_in_a_module_no_build_has_is_not_exported() {
        let exported = "#[macro_export] macro_rules! made { () => {} }";
        let case = |lib: &str, module: &str, expected: &[&str]| {
            let fixture = Fixture::new();
            fixture.lib(lib).write("app/src/macros.rs", module);
            assert_eq!(fixture.findings(), expected, "{lib}\n{module}");
        };
        case("use crate::made; mod macros;", exported, &[]);
        case("use crate::made; #[cfg(test)] mod macros;", exported, &[]);
        for cfg in [
            "feature = \"gone\"",
            "any()",
            "all(test, feature = \"gone\")",
        ] {
            let lib = format!("use crate::made; #[cfg({cfg})] mod macros;");
            case(&lib, exported, &[MISSING]);
        }
        let nested = "use crate::made; #[cfg(any())] mod outer { mod macros; }";
        let fixture = Fixture::new();
        fixture
            .lib(nested)
            .write("app/src/outer/macros.rs", exported);
        fixture.reports(&[MISSING]);
    }

    #[test]
    fn globs_lead_through_module_files() {
        let glob_case = |lib: &str, expected: &[&str]| {
            let fixture = Fixture::new();
            fixture
                .lib(lib)
                .write(
                    "app/src/inner.rs",
                    "mod deep;\npub use deep::*;\npub struct Inner;",
                )
                .write(
                    "app/src/inner/deep.rs",
                    "pub use crate::*;\npub use super::*;\npub struct Deep;",
                )
                .write("app/src/other/mod.rs", "pub mod sub;")
                .write("app/src/other/sub.rs", "pub enum Sub { A }");
            assert_eq!(fixture.findings(), expected, "{lib}");
        };
        for path in ["inner", "self::inner", "crate::inner"] {
            for name in ["Inner", "Deep"] {
                glob_case(
                    &format!("use crate::{name}; mod inner; pub use {path}::*;"),
                    &[],
                );
            }
            glob_case(
                &format!("use crate::Missing; mod inner; pub use {path}::*;"),
                &[MISSING],
            );
        }
        glob_case(
            "use crate::Sub; mod other; pub use other::{sub::*, sub};",
            &[],
        );
        glob_case(
            "use crate::A; mod other; pub use other::sub::*;",
            &[MISSING],
        );
        // Nothing brings the names in.
        glob_case("use crate::Inner; mod inner;", &[MISSING]);
        glob_case(
            "use crate::Inner; mod inner; fn f() { use inner::*; }",
            &[MISSING],
        );
        glob_case(
            "use crate::Inner; mod inner; mod m { pub use super::inner::*; }",
            &[MISSING],
        );
    }

    /// The rule stays silent when a name is declared under a `cfg`, whatever the `cfg` says.
    #[test]
    fn a_glob_of_a_module_file_that_may_be_empty() {
        let fixture = Fixture::new();
        fixture
            .lib("use crate::Inner; mod inner; pub use inner::*;")
            .write(
                "app/src/inner.rs",
                "#![cfg(feature = \"gone\")]\npub struct Inner;",
            );
        fixture.clean();
    }
}
