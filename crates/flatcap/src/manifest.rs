//! `manifestProblems`: what `package-manifest` says about one package.json.

use crate::json::{export_entry, is_object, leaves, non_null_leaves, object_entries};
use crate::paths::*;
use crate::rust::is_rust_package;
use crate::workspace::{
    file_exists, has_code_extension, local_target, relative_specifier, strip_code_extension, Env,
    PackageInfo,
};
use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

pub const DEPENDENCY_FIELDS: [&str; 4] = [
    "dependencies",
    "devDependencies",
    "peerDependencies",
    "optionalDependencies",
];

pub fn reverse_dns_name() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(?:@[a-z0-9-][a-z0-9._-]*/)[a-z][a-z0-9_-]*(?:\.[_]*[a-z0-9][a-z0-9_-]*)+$")
            .unwrap()
    })
}

/// The first segment of a package name that starts with `__`, which marks a script file and never a
/// folder. Names such as `__tests__` and `__mocks__` are the test tools' own.
pub fn script_prefixed_segment(name: &str) -> Option<&str> {
    let path = name.split_once('/').map_or(name, |(_, path)| path);
    path.split('.')
        .find(|s| s.starts_with("__") && !(s.len() > 4 && s.ends_with("__")))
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

pub fn manifest_problems(env: &Env, info: &PackageInfo) -> Vec<String> {
    let mut problems = Vec::new();
    let rust_package = is_rust_package(env.settings, info);
    let Some(manifest) = info.manifest.as_ref() else {
        return vec!["package.json must contain a valid JSON object".to_string()];
    };
    let name = info.name.as_deref();
    if !reverse_dns_name().is_match(name.unwrap_or("")) {
        problems.push("name must be a scoped reverse-DNS name".to_string());
    }
    if let Some(segment) = script_prefixed_segment(name.unwrap_or("")) {
        problems.push(format!(
            "folder {segment} must be _{}: __ marks a script file that has no bin entry, not a package",
            segment.trim_start_matches('_')
        ));
    }
    let expected = env.expected_name(&info.dir);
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
    let readme = info.dir.join("README.md");
    match std::fs::read(&readme) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
            let first = text.split('\n').next().unwrap_or("").trim_end_matches('\r');
            if first != format!("# {}", name.unwrap_or("null")) {
                problems.push("README.md title must be the package name".to_string());
            }
        }
        Err(_) => problems.push("missing README.md".to_string()),
    }
    for field in DEPENDENCY_FIELDS {
        match manifest.get(field) {
            None => continue,
            Some(Value::Object(map)) => {
                for (dep, version) in map {
                    if dep.starts_with(&format!("{}/", env.scope))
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
    for (key, value) in object_entries(manifest.get("imports")) {
        if !key.starts_with('#') || key == "#" || key.starts_with("#/") {
            problems.push(format!("invalid imports key {key}"));
        }
        if !valid_target(Some(&value)) {
            problems.push(format!("imports[{key}] has an invalid target"));
        }
        for target in leaves(Some(&value)).into_iter().flatten() {
            if target.starts_with("./") {
                match local_target(&info.dir, &target) {
                    None => problems.push(format!("imports[{key}] escapes its package: {target}")),
                    Some(file) => {
                        if !target.contains('*') && !file_exists(&file) {
                            problems
                                .push(format!("imports[{key}] target does not exist: {target}"));
                        }
                    }
                }
            } else if relative_specifier(&target)
                || target.starts_with('/')
                || target.starts_with("file:")
            {
                problems.push(format!("invalid imports target {target}"));
            }
        }
    }
    let exports = manifest.get("exports");
    let entries: Vec<(String, Option<Value>)> = if exports.is_none() && rust_package {
        Vec::new()
    } else if let Some(Value::Object(map)) = exports.filter(|v| v.is_object()) {
        if map.keys().any(|k| k.starts_with('.')) {
            map.iter()
                .map(|(k, v)| (k.clone(), Some(v.clone())))
                .collect()
        } else {
            vec![(".".to_string(), exports.cloned())]
        }
    } else {
        vec![(".".to_string(), exports.cloned())]
    };
    for (key, value) in &entries {
        if key != "." && !key.starts_with("./") {
            problems.push(format!("invalid exports key {key}"));
        }
        if !valid_target(value.as_ref()) {
            problems.push(format!("exports[{key}] has an invalid target"));
        }
        for target in non_null_leaves(value.as_ref()) {
            let Some(file) = local_target(&info.dir, &target) else {
                problems.push(format!("invalid exports[{key}] target {target}"));
                continue;
            };
            if !target.contains('*') && !file_exists(&file) {
                problems.push(format!("exports[{key}] target does not exist: {target}"));
            }
            let Some(stem) = strip_code_extension(&target) else {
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
    for (command, target) in object_entries(bin) {
        let Some(target) = target.as_str() else {
            continue;
        };
        let file = target.rsplit('/').next().unwrap_or(target);
        if file.starts_with("__") && has_code_extension(file) {
            problems.push(format!(
                "bin[{command}] must not register {target}: __ marks a script that has no bin entry, so name it _{}",
                file.trim_start_matches('_')
            ));
        }
    }
    for (filename, _) in read_dir_sorted(&info.dir) {
        let bytes = filename.as_bytes();
        if bytes.len() < 2 || bytes[0] != b'_' || bytes[1] == b'_' || !has_code_extension(&filename)
        {
            continue;
        }
        let stem = strip_code_extension(&filename).unwrap_or(&filename);
        let expected = format!("./{filename}");
        if bin.and_then(|b| b.get(stem)).and_then(Value::as_str) != Some(expected.as_str()) {
            problems.push(format!("bin[{stem}] must be ./{filename}"));
        }
    }
    problems
}
