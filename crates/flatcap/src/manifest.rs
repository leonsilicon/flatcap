//! `manifestProblems`: what `package-manifest` says about one package.json.

use crate::disk::{Kind, PackageInfo};
use crate::json::{export_entry, is_object, targets};
use crate::rust::is_rust_package;
use crate::workspace::{local_target, relative_specifier, strip_code_extension, Root};
use serde_json::Value;
use std::borrow::Cow;
use std::io::Read;
use std::path::Path;

pub const DEPENDENCY_FIELDS: [&str; 4] = [
    "dependencies",
    "devDependencies",
    "peerDependencies",
    "optionalDependencies",
];

/// `/^@[a-z0-9-][a-z0-9._-]*\/[a-z][a-z0-9_-]*(?:\._*[a-z0-9][a-z0-9_-]*)+$/`: a scoped reverse-DNS name.
pub fn is_reverse_dns_name(name: &str) -> bool {
    let word = |text: &str, first: fn(u8) -> bool| {
        text.bytes().next().is_some_and(first)
            && text
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
    };
    let lower_or_digit = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let Some((scope, path)) = name.strip_prefix('@').and_then(|n| n.split_once('/')) else {
        return false;
    };
    let scope_ok = scope
        .bytes()
        .next()
        .is_some_and(|b| lower_or_digit(b) || b == b'-')
        && scope
            .bytes()
            .all(|b| lower_or_digit(b) || matches!(b, b'.' | b'_' | b'-'));
    let Some((first, rest)) = path.split_once('.') else {
        return false;
    };
    scope_ok
        && word(first, |b| b.is_ascii_lowercase())
        && rest.split('.').all(|part| {
            word(part.trim_start_matches('_'), |b| {
                b.is_ascii_lowercase() || b.is_ascii_digit()
            })
        })
}

/// The first segment of a package name that starts with `__`, which marks a script file and never a
/// folder. Names such as `__tests__` and `__mocks__` are the test tools' own.
pub fn script_prefixed_segment(name: &str) -> Option<&str> {
    let path = name.split_once('/').map_or(name, |(_, path)| path);
    path.split('.')
        .find(|s| s.starts_with("__") && !(s.len() > 4 && s.ends_with("__")))
}

/// The first line of a file, without a BOM or line ending. `None` when it cannot be read.
fn first_line(path: &Path) -> Option<Vec<u8>> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut line = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        let read = match file.read(&mut chunk) {
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
        let end = memchr::memchr(b'\n', &chunk[..read]);
        line.extend_from_slice(&chunk[..end.unwrap_or(read)]);
        if read == 0 || end.is_some() {
            break;
        }
    }
    while line.last() == Some(&b'\r') {
        line.pop();
    }
    if line.starts_with(b"\xef\xbb\xbf") {
        line.drain(..3);
    }
    Some(line)
}

fn valid_target(value: Option<&Value>) -> bool {
    match value {
        Some(Value::String(_)) | Some(Value::Null) => true,
        Some(Value::Array(items)) => {
            !items.is_empty() && items.iter().all(|v| valid_target(Some(v)))
        }
        Some(Value::Object(map)) => {
            !map.is_empty()
                && map.iter().all(|(condition, target)| {
                    !condition.starts_with('.')
                        && (condition.is_empty() || !condition.chars().all(|c| c.is_ascii_digit()))
                        && valid_target(Some(target))
                })
        }
        _ => false,
    }
}

pub fn manifest_problems(root: &Root, info: &PackageInfo) -> Vec<String> {
    let mut problems = Vec::new();
    let disk = root.disk;
    let rust_package = is_rust_package(root, info);
    let Some(manifest) = info.manifest.as_ref() else {
        return vec!["package.json must contain a valid JSON object".to_string()];
    };
    let name = info.name.as_deref();
    if !is_reverse_dns_name(name.unwrap_or("")) {
        problems.push("name must be a scoped reverse-DNS name".to_string());
    }
    if let Some(segment) = script_prefixed_segment(name.unwrap_or("")) {
        problems.push(format!(
            "folder {segment} must be _{}: __ marks a script file that has no bin entry, not a package",
            segment.trim_start_matches('_')
        ));
    }
    let expected = root.expected_name(&info.dir);
    if name != Some(expected.as_str()) {
        problems.push(format!("name must be {expected}"));
    }
    if manifest.get("type").and_then(Value::as_str) != Some("module") {
        problems.push("type must be \"module\"".to_string());
    }
    if !rust_package && !is_object(manifest.get("imports")) {
        problems.push("imports must be an object (an empty object is allowed)".to_string());
    }
    if !rust_package {
        let main = export_entry(Some(manifest), ".");
        if !main.found || main.targets.is_empty() {
            problems.push("exports must expose a root entrypoint \".\"".to_string());
        }
    }
    let readme = disk
        .has(&info.dir, "README.md")
        .then(|| first_line(&info.dir.join("README.md")))
        .flatten();
    match readme {
        Some(line) => {
            if line.strip_prefix(b"# ") != Some(name.unwrap_or("null").as_bytes()) {
                problems.push("README.md title must be the package name".to_string());
            }
        }
        None => problems.push("missing README.md".to_string()),
    }
    for field in DEPENDENCY_FIELDS {
        match manifest.get(field) {
            None => continue,
            Some(Value::Object(map)) => {
                for (dep, version) in map {
                    if dep.starts_with(&root.scope_prefix)
                        && !version
                            .as_str()
                            .is_some_and(|v| v.starts_with("workspace:"))
                    {
                        problems.push(format!("{field}.{dep} must use workspace:"));
                    }
                }
            }
            Some(_) => problems.push(format!("{field} must be an object")),
        }
    }
    // An array has indexes for keys, as `Object.entries` gives them.
    let imports: Vec<(Cow<str>, &Value)> = match manifest.get("imports") {
        Some(Value::Object(map)) => map.iter().map(|(k, v)| (k.into(), v)).collect(),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(index, v)| (index.to_string().into(), v))
            .collect(),
        _ => Vec::new(),
    };
    for (key, value) in imports {
        if !key.starts_with('#') || key == "#" || key.starts_with("#/") {
            problems.push(format!("invalid imports key {key}"));
        }
        if !valid_target(Some(value)) {
            problems.push(format!("imports[{key}] has an invalid target"));
        }
        for target in targets(Some(value)) {
            if target.starts_with("./") {
                match local_target(disk, &info.dir, target) {
                    None => problems.push(format!("imports[{key}] escapes its package: {target}")),
                    Some(file) => {
                        if !target.contains('*') && !disk.is_file(&file) {
                            problems
                                .push(format!("imports[{key}] target does not exist: {target}"));
                        }
                    }
                }
            } else if relative_specifier(target)
                || target.starts_with('/')
                || target.starts_with("file:")
            {
                problems.push(format!("invalid imports target {target}"));
            }
        }
    }
    let exports = manifest.get("exports");
    let entries: Vec<(&str, Option<&Value>)> = match exports {
        None if rust_package => Vec::new(),
        Some(Value::Object(map)) if map.keys().any(|k| k.starts_with('.')) => {
            map.iter().map(|(k, v)| (k.as_str(), Some(v))).collect()
        }
        _ => vec![(".", exports)],
    };
    for (key, value) in entries {
        if key != "." && !key.starts_with("./") {
            problems.push(format!("invalid exports key {key}"));
        }
        if !valid_target(value) {
            problems.push(format!("exports[{key}] has an invalid target"));
        }
        for target in targets(value) {
            let Some(file) = local_target(disk, &info.dir, target) else {
                problems.push(format!("invalid exports[{key}] target {target}"));
                continue;
            };
            if !target.contains('*') && !disk.is_file(&file) {
                problems.push(format!("exports[{key}] target does not exist: {target}"));
            }
            let Some(stem) = strip_code_extension(target) else {
                continue;
            };
            let expected: Vec<String> = if key == "." {
                vec!["./+".to_string(), "./+server".to_string()]
            } else {
                let sub: String = key.chars().skip(2).collect();
                vec![
                    format!("./+{}", sub.replace('/', "__")),
                    format!("./+/{sub}"),
                ]
            };
            if !expected.iter().any(|e| e == stem) {
                problems.push(format!(
                    "exports[{key}] must use {} with a code extension",
                    expected.join(" or ")
                ));
            }
        }
    }
    let bin = manifest.get("bin");
    if bin.is_some() && !is_object(bin) {
        problems.push("bin must map command names to script paths".to_string());
    }
    for (command, target) in bin.and_then(Value::as_object).into_iter().flatten() {
        let Some(target) = target.as_str() else {
            continue;
        };
        let file = target.rsplit('/').next().unwrap_or(target);
        if file.starts_with("__") && strip_code_extension(file).is_some() {
            problems.push(format!(
                "bin[{command}] must not register {target}: __ marks a script that has no bin entry, so name it _{}",
                file.trim_start_matches('_')
            ));
        }
    }
    for entry in disk.list(&info.dir).iter() {
        let filename = &*entry.name;
        if entry.kind == Kind::Dir || !filename.starts_with('_') || filename.starts_with("__") {
            continue;
        }
        let Some(stem) = strip_code_extension(filename).filter(|_| filename.len() > 1) else {
            continue;
        };
        let expected = format!("./{filename}");
        if bin.and_then(|b| b.get(stem)).and_then(Value::as_str) != Some(expected.as_str()) {
            problems.push(format!("bin[{stem}] must be ./{filename}"));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverse_dns_names() {
        for name in [
            "@-/org.example",
            "@-/org.example.app",
            "@my.scope/com.npmjs.a-b_c",
            "@-/org.example.__parts._x9",
            "@0/a.0",
        ] {
            assert!(is_reverse_dns_name(name), "{name}");
        }
        for name in [
            "",
            "org.example",
            "@-/org",
            "@-/Org.example",
            "@-/0rg.example",
            "@-/org..example",
            "@-/org.example.",
            "@-/org._",
            "@-/org.-a",
            "@-/org.a/b",
            "@/org.example",
            "@_/org.example",
            "@-/_org.example",
            "@-/org.exämple",
        ] {
            assert!(!is_reverse_dns_name(name), "{name}");
        }
    }

    #[test]
    fn the_first_line_of_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("README.md");
        let long = "x".repeat(2000);
        for (text, expected) in [
            ("# a\nb", "# a"),
            ("\u{feff}# a\r\nb", "# a"),
            ("# a", "# a"),
            ("", ""),
            (&format!("{long}\n# a"), &*long),
        ] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(first_line(&file).unwrap(), expected.as_bytes());
        }
        assert_eq!(first_line(&dir.path().join("none")), None);
    }
}
