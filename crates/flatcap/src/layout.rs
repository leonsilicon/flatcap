//! The repository-level checks of `no-unpackaged-files` and `component-packages`.

use crate::paths::*;
use crate::workspace::{relative_path, Env};
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

const SKIPPED_DIRECTORIES: [&str; 4] = ["node_modules", "dist", "build", "coverage"];

fn real(path: &Path) -> std::path::PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| normalize(path))
}

pub(crate) fn trim_slashes(value: &str) -> String {
    let mut s = value;
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    s.trim_end_matches('/').to_string()
}

/// Tracked files below `directories` (relative to the root), as root-relative POSIX paths. Uses
/// `git ls-files --cached` when the root is itself a Git repository root, else walks the file system.
pub fn repository_files(env: &Env, directories: &[String]) -> Vec<String> {
    let mut existing: Vec<String> = Vec::new();
    for dir in directories {
        if !existing.contains(dir) && exists(&env.root.join(dir)) {
            existing.push(dir.clone());
        }
    }
    if existing.is_empty() {
        return Vec::new();
    }
    let toplevel = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(&env.root)
        .output();
    if let Ok(top) = toplevel {
        if top.status.success()
            && real(Path::new(String::from_utf8_lossy(&top.stdout).trim())) == real(&env.root)
        {
            let listed = Command::new("git")
                .args(["ls-files", "-z", "--cached", "--"])
                .args(&existing)
                .current_dir(&env.root)
                .output();
            if let Ok(listed) = listed {
                if listed.status.success() {
                    return String::from_utf8_lossy(&listed.stdout)
                        .split('\0')
                        .filter(|s| !s.is_empty())
                        // Deleted but still indexed, or a submodule gitlink directory.
                        .filter(|file| is_file(&env.root.join(file)))
                        .map(str::to_owned)
                        .collect();
                }
            }
        }
    }
    let mut result = Vec::new();
    fn visit(env: &Env, dir: &str, result: &mut Vec<String>) {
        for (name, file_type) in read_dir_sorted(&env.root.join(dir)) {
            if name.starts_with('.') || SKIPPED_DIRECTORIES.contains(&name.as_str()) {
                continue;
            }
            let relative = format!("{dir}/{name}");
            if file_type.is_dir() {
                visit(env, &relative, result);
            } else if file_type.is_file() {
                result.push(relative);
            }
        }
    }
    for dir in &existing {
        let normalized = relative_path(Path::new("/"), &normalize(&Path::new("/").join(dir)));
        let normalized = normalized.trim_end_matches('/');
        visit(
            env,
            if normalized.is_empty() {
                "."
            } else {
                normalized
            },
            &mut result,
        );
    }
    result
}

pub fn component_roots(env: &Env) -> Vec<String> {
    match &env.settings.component_roots {
        Some(roots) => roots.iter().map(|r| trim_slashes(r)).collect(),
        None => {
            let rel = relative_path(&env.root, &env.packages);
            vec![if rel.is_empty() { ".".to_string() } else { rel }]
        }
    }
}

fn component_folders(env: &Env) -> Vec<String> {
    env.settings
        .component_folders
        .clone()
        .unwrap_or_else(|| vec!["components".to_string(), "_components".to_string()])
}

fn allowed_unpackaged(env: &Env) -> Vec<String> {
    env.settings
        .allow_unpackaged_paths
        .clone()
        .unwrap_or_default()
        .iter()
        .map(|p| trim_slashes(p))
        .collect()
}

/// True when `relative` equals `prefix` or lies below it (POSIX, root-relative).
pub(crate) fn under_prefix(relative: &str, prefix: &str) -> bool {
    prefix.is_empty()
        || prefix == "."
        || relative == prefix
        || relative.starts_with(&format!("{prefix}/"))
}

#[derive(PartialEq, Eq)]
pub enum ComponentProblem {
    Group,
    Source,
}

/// Classifies a root-relative POSIX path in a component folder.
pub fn component_problem(env: &Env, relative: &str) -> Option<ComponentProblem> {
    // /(?:^|\/)(?:@[^/]+|__tests__)\//
    let segs: Vec<&str> = relative.split('/').collect();
    if segs.len() > 1
        && segs[..segs.len() - 1]
            .iter()
            .any(|s| (s.starts_with('@') && s.len() > 1) || *s == "__tests__")
    {
        return None;
    }
    if !component_roots(env)
        .iter()
        .any(|root| under_prefix(relative, root))
    {
        return None;
    }
    let parts = segs;
    let folders = component_folders(env);
    let group = parts
        .iter()
        .enumerate()
        .rev()
        .find(|(index, part)| *index < parts.len() - 1 && folders.iter().any(|f| f == *part))
        .map(|(i, _)| i)?;
    if parts.last() == Some(&"package.json") && group + 2 == parts.len() {
        return Some(ComponentProblem::Group);
    }
    if !(relative.ends_with(".ts") || relative.ends_with(".tsx")) {
        return None;
    }
    let mut end = parts.len() - 1;
    while end > group + 1 {
        let mut dir = env.root.clone();
        for part in &parts[..end] {
            dir.push(part);
        }
        if exists(&dir.join("package.json")) {
            return None;
        }
        end -= 1;
    }
    Some(ComponentProblem::Source)
}

/// Root-relative paths under packagesDir that no package.json owns.
pub fn unpackaged_files(env: &Env) -> Vec<String> {
    let packages_dir = relative_path(&env.root, &env.packages);
    if packages_dir.is_empty()
        || packages_dir.starts_with("..")
        || Path::new(&packages_dir).is_absolute()
    {
        return Vec::new();
    }
    let allowed = allowed_unpackaged(env);
    let mut owners: HashMap<String, bool> = HashMap::new();
    fn owned(
        env: &Env,
        packages_dir: &str,
        owners: &mut HashMap<String, bool>,
        directory: &str,
    ) -> bool {
        if directory == packages_dir || !under_prefix(directory, packages_dir) {
            return false;
        }
        if let Some(found) = owners.get(directory) {
            return *found;
        }
        let value = exists(&env.root.join(directory).join("package.json")) || {
            let parent = match directory.rfind('/') {
                Some(i) => &directory[..i],
                None => ".",
            };
            owned(env, packages_dir, owners, parent)
        };
        owners.insert(directory.to_string(), value);
        value
    }
    repository_files(env, std::slice::from_ref(&packages_dir))
        .into_iter()
        .filter(|file| {
            let parent = match file.rfind('/') {
                Some(i) => &file[..i],
                None => ".",
            };
            !owned(env, &packages_dir, &mut owners, parent)
                && !allowed.iter().any(|prefix| under_prefix(file, prefix))
        })
        .collect()
}
