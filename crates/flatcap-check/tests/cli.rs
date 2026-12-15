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
    let output = Command::new(env!("CARGO_BIN_EXE_flatcap-check"))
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
