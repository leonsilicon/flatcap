//! End to end: the binary over a small workspace.

use std::fs;
use std::path::Path;
use std::process::Command;

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn package(root: &Path, location: &str, name: &str) {
    let manifest = format!(
        r##"{{"name":"{name}","type":"module","imports":{{"#impl":"./impl.ts"}},"exports":{{".":"./+.ts"}}}}"##
    );
    write(
        root,
        &format!("packages/{location}/package.json"),
        &manifest,
    );
    write(
        root,
        &format!("packages/{location}/README.md"),
        &format!("# {name}\n"),
    );
    write(
        root,
        &format!("packages/{location}/+.ts"),
        "export { value } from \"#impl\";\n",
    );
    write(
        root,
        &format!("packages/{location}/impl.ts"),
        "export const value = 1;\n",
    );
}

fn run(root: &Path, extra: &[&str]) -> (i32, serde_json::Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_flatcap"))
        .arg("check")
        .args(["--cwd", root.to_str().unwrap(), "--format", "json"])
        .args(extra)
        .output()
        .unwrap();
    let findings = serde_json::from_slice(&output.stdout).unwrap_or(serde_json::Value::Null);
    (output.status.code().unwrap(), findings)
}

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "package.json",
        r#"{"private":true,"type":"module","workspaces":["packages/**"]}"#,
    );
    package(root, "org/example/app", "@-/org.example.app");
    dir
}

#[test]
fn a_clean_workspace_has_no_findings() {
    let dir = workspace();
    let (code, findings) = run(dir.path(), &[]);
    assert_eq!((code, findings), (0, serde_json::json!([])));
}

#[test]
fn a_wrong_package_name_is_reported_with_its_rule_and_position() {
    let dir = workspace();
    package(dir.path(), "org/example/other", "@-/wrong");
    let (code, findings) = run(dir.path(), &[]);
    assert_eq!(code, 1);
    let rules: Vec<&str> = findings
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["ruleId"].as_str().unwrap())
        .collect();
    assert!(
        rules.contains(&"flatcap/package-name-matches-path"),
        "{rules:?}"
    );
}

#[test]
fn suppression_comments_and_ignore_patterns_apply() {
    let dir = workspace();
    let root = dir.path();
    write(
        root,
        "packages/org/example/app/impl.ts",
        "// oxlint-disable-next-line flatcap/no-relative-imports\nexport { x } from \"./other.ts\";\n",
    );
    write(
        root,
        "packages/org/example/app/other.ts",
        "export const x = 1;\n",
    );
    let (_, findings) = run(root, &[]);
    assert!(
        findings
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["ruleId"] != "flatcap/no-relative-imports"),
        "{findings}"
    );
    write(
        root,
        "packages/org/example/app/impl.ts",
        "export { x } from \"./other.ts\";\n",
    );
    let (code, findings) = run(root, &[]);
    assert_eq!(code, 1);
    assert!(findings
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["ruleId"] == "flatcap/no-relative-imports"));
    let (_, ignored) = run(root, &["--ignore-pattern", "**/impl.ts"]);
    assert!(ignored
        .as_array()
        .unwrap()
        .iter()
        .all(|f| !f["file"].as_str().unwrap().ends_with("impl.ts")));
}

#[test]
fn ignore_patterns_leave_out_manifests() {
    let dir = workspace();
    let root = dir.path();
    // A copy of somebody's package, and a wrong package that no pattern covers.
    let copied = "packages/org/example/app/fixtures/copied/package.json";
    write(root, copied, r#"{"name":"copied"}"#);
    let wrong = "packages/org/example/wrong/package.json";
    write(root, wrong, r#"{"name":"wrong"}"#);
    let manifests = |extra: &[&str]| -> Vec<String> {
        let (_, findings) = run(root, extra);
        let findings = findings.as_array().unwrap().iter();
        findings
            .filter(|f| f["ruleId"] == "flatcap/package-manifest")
            .map(|f| f["file"].as_str().unwrap().to_string())
            .collect()
    };
    let reported = |files: &[String], file: &str| files.iter().any(|f| f.ends_with(file));

    let all = manifests(&[]);
    assert!(reported(&all, copied) && reported(&all, wrong), "{all:?}");
    for pattern in [
        "packages/org/example/app/fixtures/**",
        "fixtures/",
        "**/copied/package.json",
    ] {
        // The whole workspace, and one directory of it.
        for path in [".", "packages/org"] {
            let left = manifests(&["--ignore-pattern", pattern, path]);
            assert!(!reported(&left, copied), "{pattern} {path}: {left:?}");
            assert!(reported(&left, wrong), "{pattern} {path}: {left:?}");
        }
    }
    let settings = r#"{"ignorePatterns":["fixtures/"]}"#;
    assert!(!reported(&manifests(&["--settings", settings]), copied));
}

#[test]
fn the_root_package_json_configures_the_check() {
    let dir = workspace();
    let root = dir.path();
    write(
        root,
        "packages/org/example/app/impl.ts",
        "export { x } from \"./other.ts\";\n",
    );
    write(
        root,
        "packages/org/example/app/other.ts",
        "export const x = 1;\n",
    );
    let relative = |findings: &serde_json::Value| {
        findings
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["ruleId"] == "flatcap/no-relative-imports")
    };
    assert!(relative(&run(root, &[]).1));
    write(
        root,
        "package.json",
        r#"{"private":true,"type":"module","workspaces":["packages/**"],"flatcap":{"ignorePatterns":["**/impl.ts"]}}"#,
    );
    assert!(!relative(&run(root, &[]).1));
    // --settings replaces the field.
    assert!(relative(&run(root, &["--settings", "{}"]).1));
    // A misspelt setting type is a usage error.
    write(
        root,
        "package.json",
        r#"{"private":true,"type":"module","workspaces":["packages/**"],"flatcap":{"scope":3}}"#,
    );
    assert_eq!(run(root, &[]).0, 2);
}

#[test]
fn a_manifest_problem_is_reported_once_at_its_manifest() {
    let dir = workspace();
    let root = dir.path();
    // A package whose manifest names a missing import target, with several source files.
    write(
        root,
        "packages/org/example/app/package.json",
        r##"{"name":"@-/org.example.app","type":"module","imports":{"#impl":"./impl.ts","#gone":"./gone.ts"},"exports":{".":"./+.ts"}}"##,
    );
    write(
        root,
        "packages/org/example/app/second.ts",
        "export const second = 2;\n",
    );
    write(
        root,
        "packages/org/example/app/third.ts",
        "export const third = 3;\n",
    );
    let (code, findings) = run(root, &[]);
    assert_eq!(code, 1);
    let manifest: Vec<&serde_json::Value> = findings
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["ruleId"] == "flatcap/package-manifest")
        .collect();
    assert_eq!(manifest.len(), 1, "{findings}");
    assert!(manifest[0]["file"]
        .as_str()
        .unwrap()
        .ends_with("packages/org/example/app/package.json"));
    assert_eq!(
        (&manifest[0]["line"], &manifest[0]["column"]),
        (&1.into(), &1.into())
    );
}

#[test]
fn workspace_checks_run_without_a_code_file_at_the_root() {
    let dir = workspace();
    let root = dir.path();
    // A package with no code file, and a stray file outside any package.
    write(
        root,
        "packages/org/empty/package.json",
        r#"{"name":"wrong"}"#,
    );
    write(root, "packages/org/stray.md", "stray\n");
    let (code, findings) = run(root, &[]);
    assert_eq!(code, 1);
    let rules: Vec<(&str, &str)> = findings
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (f["ruleId"].as_str().unwrap(), f["file"].as_str().unwrap()))
        .collect();
    assert!(
        rules
            .iter()
            .any(|(rule, file)| *rule == "flatcap/package-manifest"
                && file.ends_with("packages/org/empty/package.json")),
        "{rules:?}"
    );
    assert!(
        rules
            .iter()
            .any(|(rule, file)| *rule == "flatcap/no-unpackaged-files"
                && file.ends_with("packages/org/stray.md")),
        "{rules:?}"
    );
}

#[test]
fn custom_rust_entry_paths_and_rust_entry_path_setting() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "package.json",
        r#"{"private":true,"type":"module","workspaces":["packages/**"]}"#,
    );
    write(
        root,
        "Cargo.toml",
        r#"[workspace]
members = [
  "packages/org/example/root-lib",
  "packages/org/example/custom-dir",
  "packages/org/example/bin-only"
]

[workspace.dependencies.org-example-root-lib]
path = "packages/org/example/root-lib"

[workspace.dependencies.org-example-custom-dir]
path = "packages/org/example/custom-dir"

[workspace.dependencies.org-example-bin-only]
path = "packages/org/example/bin-only"
"#,
    );

    // 1. [lib] path = "+.rs" at package root
    write(
        root,
        "packages/org/example/root-lib/package.json",
        r#"{"name":"@-/org.example.root-lib","type":"module"}"#,
    );
    write(
        root,
        "packages/org/example/root-lib/README.md",
        "# @-/org.example.root-lib\n",
    );
    write(
        root,
        "packages/org/example/root-lib/Cargo.toml",
        "[package]\nname = \"org-example-root-lib\"\nversion = \"0.1.0\"\n\n[lib]\npath = \"+.rs\"\n",
    );
    write(
        root,
        "packages/org/example/root-lib/+.rs",
        "mod helper;\npub fn ok() { helper::go(); }\n",
    );
    write(
        root,
        "packages/org/example/root-lib/helper.rs",
        "pub fn go() {}\n",
    );

    // 2. [lib] path = "rust/entry.rs" in custom subdir
    write(
        root,
        "packages/org/example/custom-dir/package.json",
        r#"{"name":"@-/org.example.custom-dir","type":"module"}"#,
    );
    write(
        root,
        "packages/org/example/custom-dir/README.md",
        "# @-/org.example.custom-dir\n",
    );
    write(
        root,
        "packages/org/example/custom-dir/Cargo.toml",
        "[package]\nname = \"org-example-custom-dir\"\nversion = \"0.1.0\"\n\n[lib]\npath = \"rust/entry.rs\"\n",
    );
    write(
        root,
        "packages/org/example/custom-dir/rust/entry.rs",
        "pub fn ok() {}\n",
    );

    // 3. Bin-only crate with [[bin]] path = "_tool.rs" at package root
    write(
        root,
        "packages/org/example/bin-only/package.json",
        r#"{"name":"@-/org.example.bin-only","type":"module"}"#,
    );
    write(
        root,
        "packages/org/example/bin-only/README.md",
        "# @-/org.example.bin-only\n",
    );
    write(
        root,
        "packages/org/example/bin-only/Cargo.toml",
        "[package]\nname = \"org-example-bin-only\"\nversion = \"0.1.0\"\n\n[[bin]]\nname = \"tool\"\npath = \"_tool.rs\"\n",
    );
    write(
        root,
        "packages/org/example/bin-only/_tool.rs",
        "fn main() {}\n",
    );

    // Without rustEntryPath, all three layouts pass cleanly.
    let (code, findings) = run(root, &[]);
    assert_eq!((code, findings), (0, serde_json::json!([])));

    // With rustEntryPath: "+.rs", root-lib and bin-only pass, while custom-dir fails.
    let (code, findings) = run(root, &["--settings", r#"{"rustEntryPath":"+.rs"}"#]);
    assert_eq!(code, 1);
    let msgs: Vec<(&str, &str)> = findings
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (f["file"].as_str().unwrap(), f["message"].as_str().unwrap()))
        .collect();
    assert_eq!(msgs.len(), 1, "{msgs:?}");
    assert!(msgs[0]
        .0
        .ends_with("packages/org/example/custom-dir/package.json"));
    assert!(
        msgs[0].1.contains("[lib] path must be \"+.rs\""),
        "{msgs:?}"
    );
}

/// Problems in the manifest of the one Rust package of a workspace, which has these files besides its manifests.
fn rust_package(targets: &str, files: &[(&str, &str)]) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "package.json",
        r#"{"private":true,"type":"module","workspaces":["packages/**"]}"#,
    );
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"packages/org/example/sound\"]\n\n[workspace.dependencies.org-example-sound]\npath = \"packages/org/example/sound\"\n",
    );
    let cargo =
        format!("[package]\nname = \"org-example-sound\"\nversion = \"0.1.0\"\n\n{targets}");
    let manifests = [
        (
            "package.json",
            r#"{"name":"@-/org.example.sound","type":"module"}"#,
        ),
        ("README.md", "# @-/org.example.sound\n"),
        ("Cargo.toml", cargo.as_str()),
    ];
    for (file, text) in manifests.iter().chain(files) {
        write(root, &format!("packages/org/example/sound/{file}"), text);
    }
    let (_, findings) = run(root, &["--rule", "package-manifest"]);
    let findings = findings.as_array().unwrap();
    findings
        .iter()
        .flat_map(|finding| finding["message"].as_str().unwrap().split("; "))
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_test_file_is_reported_only_when_nothing_compiles_it() {
    let targets =
        "[lib]\npath = \"+.rs\"\n\n[[test]]\nname = \"run\"\npath = \"__tests__/main.rs\"\n";
    let used = [
        ("+.rs", "mod mixer;\npub mod queue {\n    #[cfg(test)]\n    #[path = \"../__tests__/queue.rs\"]\n    mod tests;\n}\n"),
        ("mixer.rs", "#[cfg(test)]\n#[path = \"__tests__/mixer.rs\"]\nmod tests;\n"),
        ("__tests__/mixer.rs", "mod support;\n"),
        ("__tests__/support.rs", ""),
        ("__tests__/queue.rs", ""),
        ("__tests__/main.rs", "mod helpers;\n"),
        ("__tests__/helpers.rs", ""),
    ];
    assert_eq!(rust_package(targets, &used), Vec::<String>::new());

    // Neither a comment, nor a file that is no module itself, nor the build script makes a file a test.
    let unused = [
        ("+.rs", "// #[path = \"__tests__/old.rs\"]\n// mod old;\n"),
        ("stray.rs", "#[path = \"__tests__/stray.rs\"]\nmod tests;\n"),
        (
            "build.rs",
            "#[path = \"__tests__/build.rs\"]\nmod tests;\nfn main() {}\n",
        ),
        ("__tests__/build.rs", ""),
        ("__tests__/main.rs", ""),
        ("__tests__/old.rs", "mod older;\n"),
        ("__tests__/older.rs", ""),
        ("__tests__/stray.rs", ""),
    ];
    let problems = rust_package(targets, &unused);
    let named: Vec<&str> = problems
        .iter()
        .filter_map(|problem| problem.split_once("nothing compiles ")?.1.split(';').next())
        .collect();
    assert_eq!(
        named,
        ["build", "old", "older", "stray"].map(|name| format!("__tests__/{name}.rs")),
        "{problems:?}"
    );

    // Where a module's file depends on the platform, what is left out is not known.
    let unsure = [
        (
            "+.rs",
            "#[cfg_attr(unix, path = \"__tests__/unix.rs\")]\nmod tests;\n",
        ),
        ("__tests__/main.rs", ""),
        ("__tests__/unix.rs", ""),
    ];
    assert_eq!(rust_package(targets, &unsure), Vec::<String>::new());
}

fn rules_at(findings: &serde_json::Value) -> Vec<(String, String)> {
    findings
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            let file = f["file"].as_str().unwrap();
            let file = file
                .rsplit_once("/packages/")
                .map_or(file, |(_, rest)| rest);
            let rule = f["ruleId"].as_str().unwrap().trim_start_matches("flatcap/");
            (file.to_string(), rule.to_string())
        })
        .collect()
}

fn listed(root: &Path, extra: &[&str]) -> Vec<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_flatcap"))
        .args(["check", "--list-files", "--cwd", root.to_str().unwrap()])
        .args(extra)
        .output()
        .unwrap();
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| line.rsplit_once("/packages/").unwrap().1.to_string())
        .collect()
}

#[test]
fn ignore_files_apply_as_git_reads_them() {
    let dir = workspace();
    let root = dir.path();
    write(
        root,
        ".gitignore",
        "out/\n*.gen.ts\n!keep.gen.ts\n/packages/a/rooted.ts\n",
    );
    write(root, ".ignore", "packages/a/quiet.ts\n");
    write(root, "packages/a/.gitignore", "nested.ts\n!out.gen.ts\n");
    for file in [
        "a/out/x.ts",
        "a/x.gen.ts",
        "a/keep.gen.ts",
        "a/out.gen.ts",
        "a/rooted.ts",
        "a/b/rooted.ts",
        "a/quiet.ts",
        "a/nested.ts",
        "a/b/nested.ts",
        "a/node_modules/x/index.ts",
        "a/.hidden/x.ts",
        "a/text.md",
        "a/z.mts",
    ] {
        write(root, &format!("packages/{file}"), "");
    }
    let expected = [
        "a/.hidden/x.ts",
        "a/b/rooted.ts",
        "a/keep.gen.ts",
        "a/out.gen.ts",
        "a/z.mts",
    ];
    assert_eq!(listed(root, &["packages/a"]), expected);
    let all = listed(root, &[]);
    assert!(expected.iter().all(|file| all.iter().any(|f| f == file)));
    assert_eq!(all.len(), expected.len() + 2, "{all:?}");
    assert_eq!(
        listed(root, &["packages/a", "--ignore-pattern", "packages/a/b/**"]),
        ["a/.hidden/x.ts", "a/keep.gen.ts", "a/out.gen.ts", "a/z.mts"]
    );
    // A file that is asked for is checked, ignored or not, and only once.
    assert_eq!(
        listed(root, &["packages/a/nested.ts", "packages/a/nested.ts"]),
        ["a/nested.ts"]
    );
}

#[test]
fn a_repository_inside_the_workspace_has_its_own_gitignore() {
    let dir = workspace();
    let root = dir.path();
    write(root, ".gitignore", "*.gen.ts\n");
    write(root, "packages/a/x.gen.ts", "");
    write(root, "packages/b/.git/HEAD", "");
    write(root, "packages/b/x.gen.ts", "");
    let files = listed(root, &[]);
    assert!(files.contains(&"b/x.gen.ts".to_string()), "{files:?}");
    assert!(!files.contains(&"a/x.gen.ts".to_string()), "{files:?}");
}

#[test]
fn ignored_code_still_has_its_manifest_checked() {
    let dir = workspace();
    let root = dir.path();
    package(root, "org/example/other", "@-/wrong");
    let (_, findings) = run(root, &["--ignore-pattern", "packages/org/example/other/**"]);
    assert_eq!(
        rules_at(&findings),
        [(
            "org/example/other/package.json".to_string(),
            "package-manifest".to_string()
        )]
    );
}

#[test]
fn a_directory_is_checked_with_the_packages_that_hold_no_code() {
    let dir = workspace();
    let root = dir.path();
    write(
        root,
        "packages/org/other/empty/package.json",
        r#"{"name":"wrong"}"#,
    );
    write(root, "packages/org/stray.md", "");
    let manifest = |file: &str| (file.to_string(), "package-manifest".to_string());
    for path in ["packages/org/other", "packages/org/other/empty"] {
        let (code, findings) = run(root, &[path]);
        assert_eq!(code, 1);
        assert_eq!(
            rules_at(&findings),
            [manifest("org/other/empty/package.json")]
        );
    }
    assert_eq!(run(root, &["packages/org/example"]).0, 0);
    // What is outside any package is a question about the whole workspace.
    let (_, findings) = run(root, &[]);
    assert_eq!(
        rules_at(&findings),
        [
            manifest("org/other/empty/package.json"),
            (
                "org/stray.md".to_string(),
                "no-unpackaged-files".to_string()
            )
        ]
    );
}

#[test]
fn a_target_that_is_not_part_of_the_repository_yet_is_found_on_disk() {
    let dir = workspace();
    let root = dir.path();
    write(root, ".gitignore", "generated/\n");
    write(
        root,
        "packages/org/example/app/package.json",
        r##"{"name":"@-/org.example.app","type":"module","imports":{"#impl":"./impl.ts","#made":"./generated/made.ts"},"exports":{".":"./+.ts"}}"##,
    );
    assert_eq!(run(root, &[]).0, 1);
    write(
        root,
        "packages/org/example/app/generated/made.ts",
        "export const made = 1;\n",
    );
    assert_eq!(run(root, &[]), (0, serde_json::json!([])));
}

#[test]
fn a_name_in_the_wrong_case_is_missing_on_every_platform() {
    let dir = workspace();
    let root = dir.path();
    write(
        root,
        "packages/org/example/app/package.json",
        r##"{"name":"@-/org.example.app","type":"module","imports":{"#impl":"./Impl.ts"},"exports":{".":"./+.ts"}}"##,
    );
    let (_, findings) = run(root, &[]);
    assert_eq!(
        rules_at(&findings),
        [
            (
                "org/example/app/+.ts".to_string(),
                "no-unresolved-imports".to_string()
            ),
            (
                "org/example/app/package.json".to_string(),
                "package-manifest".to_string()
            )
        ]
    );
}

#[test]
fn deeply_nested_code_does_not_overflow_the_stack() {
    let dir = workspace();
    let nested = format!(
        "export const value = {}1{};\n",
        "(".repeat(20_000),
        ")".repeat(20_000)
    );
    write(dir.path(), "packages/org/example/app/impl.ts", &nested);
    assert_eq!(run(dir.path(), &[]).0, 0);
}

#[test]
fn what_cannot_be_checked_is_named() {
    let dir = workspace();
    let root = dir.path();
    write(root, "packages/org/example/app/broken.ts", "const = ;\n");
    fs::write(
        root.join("packages/org/example/app/binary.ts"),
        [0xff, 0xfe, 0x00],
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_flatcap"))
        .args([
            "check",
            "--cwd",
            root.to_str().unwrap(),
            "packages",
            "gone.ts",
        ])
        .output()
        .unwrap();
    let messages = String::from_utf8(output.stderr).unwrap();
    for expected in [
        "gone.ts (does not exist)",
        "app/broken.ts (does not parse)",
        "app/binary.ts (cannot be read as UTF-8 text)",
    ] {
        assert!(messages.contains(expected), "{messages}");
    }
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn a_reader_that_stops_early_is_no_error() {
    let dir = workspace();
    let root = dir.path();
    for i in 0..400 {
        write(
            root,
            &format!("packages/org/stray/{i}/{}.md", "x".repeat(200)),
            "",
        );
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_flatcap"))
        .args(["check", "--cwd", root.to_str().unwrap()])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let messages = String::from_utf8(output.stderr).unwrap();
    assert_eq!(messages, "flatcap: 400 findings in 2 files\n");
}

#[cfg(unix)]
#[test]
fn a_directory_that_cannot_be_read_is_named() {
    use std::os::unix::fs::PermissionsExt;
    let dir = workspace();
    let root = dir.path();
    let locked = root.join("packages/org/example/app/locked");
    fs::create_dir_all(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    // Permissions do not stop root.
    if fs::read_dir(&locked).is_err() {
        let output = Command::new(env!("CARGO_BIN_EXE_flatcap"))
            .args(["check", "--cwd", root.to_str().unwrap()])
            .output()
            .unwrap();
        let messages = String::from_utf8(output.stderr).unwrap();
        assert!(
            messages.contains("app/locked (cannot be read)"),
            "{messages}"
        );
    }
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
}
