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
