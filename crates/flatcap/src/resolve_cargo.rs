//! A Cargo workspace as the resolution rules see it: members, their targets and dependencies, the
//! crate names in Cargo.lock, and the dependency declarations Cargo itself would refuse.

use crate::paths::*;
use crate::rust::normalize_crate_lib_name;
use ignore::gitignore::GitignoreBuilder;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use toml::de::{DeTable, DeValue};
use toml::{Table, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepKind {
    Normal,
    Dev,
    Build,
}

#[derive(Debug)]
pub struct Dep {
    pub key: String,
    /// The package the dependency resolves to (`package = "…"`, else the key).
    pub package: String,
    pub renamed: bool,
    pub kind: DepKind,
    /// The directory of a path dependency.
    pub dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Lib,
    Bin,
    Test,
    Bench,
    Example,
    Build,
}

#[derive(Debug)]
pub struct Target {
    pub kind: TargetKind,
    pub root: PathBuf,
}

#[derive(Debug)]
pub struct Package {
    pub dir: PathBuf,
    pub manifest: PathBuf,
    pub name: String,
    pub lib_name: String,
    pub edition_2015: bool,
    pub features: HashSet<String>,
    pub deps: Vec<Dep>,
    pub targets: Vec<Target>,
}

/// A problem in a manifest, at a byte range of that manifest.
#[derive(Debug)]
pub struct ManifestProblem {
    pub file: PathBuf,
    pub message_id: &'static str,
    pub message: String,
    pub span: Range<usize>,
}

#[derive(Debug)]
pub struct Workspace {
    pub root: PathBuf,
    pub packages: Vec<Package>,
    /// Normalized name to package name, for every package in Cargo.lock.
    pub locked: HashMap<String, String>,
    pub locked_versions: HashMap<String, Vec<String>>,
    /// Package name to directory, for `[patch]` entries with a path.
    pub patched: HashMap<String, PathBuf>,
    pub problems: Vec<ManifestProblem>,
    /// Directories in `[workspace].exclude` that are workspaces of their own.
    pub standalone: Vec<PathBuf>,
}

struct Manifest {
    text: String,
    value: Table,
}

fn read_manifest(path: &Path) -> Option<Manifest> {
    let text = std::fs::read_to_string(path).ok()?;
    let value = text.parse::<Table>().ok()?;
    Some(Manifest { text, value })
}

fn has_table(path: &Path, key: &str) -> bool {
    read_manifest(path).is_some_and(|m| m.value.get(key).is_some_and(Value::is_table))
}

/// The root of the Cargo workspace `start` belongs to: the nearest manifest with `[workspace]`, or the
/// nearest package when no workspace encloses it.
pub fn workspace_root(start: &Path) -> Option<PathBuf> {
    let mut package = None;
    let mut dir = Some(start);
    while let Some(current) = dir {
        let manifest = current.join("Cargo.toml");
        if is_file(&manifest) {
            if has_table(&manifest, "workspace") {
                return Some(current.to_path_buf());
            }
            if package.is_none() {
                package = Some(current.to_path_buf());
            }
        }
        dir = current.parent();
    }
    package
}

/// Whether Git ignores `path`. A generated file that is not there yet is not a finding.
pub fn ignored(root: &Path, path: &Path) -> bool {
    let mut dirs: Vec<&Path> = path
        .ancestors()
        .skip(1)
        .take_while(|dir| inside(root, dir))
        .collect();
    dirs.reverse();
    for dir in dirs {
        let file = dir.join(".gitignore");
        if !is_file(&file) {
            continue;
        }
        let mut builder = GitignoreBuilder::new(dir);
        builder.add(&file);
        let Ok(matcher) = builder.build() else {
            continue;
        };
        if inside(dir, path) && matcher.matched_path_or_any_parents(path, false).is_ignore() {
            return true;
        }
    }
    false
}

pub(crate) fn expand_member(root: &Path, pattern: &str) -> Vec<PathBuf> {
    let mut dirs = vec![root.to_path_buf()];
    for part in pattern.split('/').filter(|p| !p.is_empty() && *p != ".") {
        if part == ".." {
            for dir in &mut dirs {
                dir.pop();
            }
        } else if part.contains(['*', '?', '[']) {
            let Ok(glob) = globset::Glob::new(part) else {
                return Vec::new();
            };
            let matcher = glob.compile_matcher();
            let mut next = Vec::new();
            for dir in &dirs {
                for (name, _) in read_dir_sorted(dir) {
                    let path = dir.join(&name);
                    if is_dir(&path) && !name.starts_with('.') && matcher.is_match(&name) {
                        next.push(path);
                    }
                }
            }
            dirs = next;
        } else {
            for dir in &mut dirs {
                dir.push(part);
            }
        }
    }
    dirs
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn package_name(manifest: &Table) -> Option<&str> {
    manifest.get("package")?.as_table()?.get("name")?.as_str()
}

fn lib_name(manifest: &Table) -> Option<String> {
    let explicit = manifest
        .get("lib")
        .and_then(Value::as_table)
        .and_then(|lib| lib.get("name"))
        .and_then(Value::as_str);
    match explicit {
        Some(name) => Some(name.to_string()),
        None => package_name(manifest).map(normalize_crate_lib_name),
    }
}

/// Every `[dependencies]`-like table of a manifest, target-specific ones included.
fn dependency_tables(manifest: &Table) -> Vec<(DepKind, &Table)> {
    let mut scopes: Vec<&Table> = vec![manifest];
    if let Some(Value::Table(targets)) = manifest.get("target") {
        scopes.extend(targets.values().filter_map(Value::as_table));
    }
    let mut out = Vec::new();
    for scope in scopes {
        for (key, kind) in [
            ("dependencies", DepKind::Normal),
            ("dev-dependencies", DepKind::Dev),
            ("dev_dependencies", DepKind::Dev),
            ("build-dependencies", DepKind::Build),
            ("build_dependencies", DepKind::Build),
        ] {
            if let Some(Value::Table(deps)) = scope.get(key) {
                out.push((kind, deps));
            }
        }
    }
    out
}

/// Where `keys` is written in a manifest, for a finding's position.
fn locate(text: &str, keys: &[&str]) -> Range<usize> {
    fn descend(table: &DeTable<'_>, keys: &[&str]) -> Option<Range<usize>> {
        let (first, rest) = keys.split_first()?;
        let (key, value) = table.iter().find(|(k, _)| k.get_ref().as_ref() == *first)?;
        if rest.is_empty() {
            return Some(key.span());
        }
        match value.get_ref() {
            DeValue::Table(inner) => descend(inner, rest),
            DeValue::Array(items) => items.iter().find_map(|item| match item.get_ref() {
                DeValue::String(s) if rest.len() == 1 && s.as_ref() == rest[0] => Some(item.span()),
                _ => None,
            }),
            _ => None,
        }
    }
    DeTable::parse(text)
        .ok()
        .and_then(|root| descend(root.get_ref(), keys))
        .unwrap_or(0..0)
}

/// Where a dependency's key is written, in whichever dependency table declares it.
fn locate_dependency(text: &str, key: &str) -> Range<usize> {
    fn search(table: &DeTable<'_>, key: &str) -> Option<Range<usize>> {
        for (name, value) in table.iter() {
            let DeValue::Table(inner) = value.get_ref() else {
                continue;
            };
            let name = name.get_ref().as_ref();
            if matches!(
                name,
                "dependencies"
                    | "dev-dependencies"
                    | "dev_dependencies"
                    | "build-dependencies"
                    | "build_dependencies"
            ) {
                if let Some((found, _)) = inner.iter().find(|(k, _)| k.get_ref().as_ref() == key) {
                    return Some(found.span());
                }
            } else if let Some(found) = search(inner, key) {
                return Some(found);
            }
        }
        None
    }
    DeTable::parse(text)
        .ok()
        .and_then(|root| search(root.get_ref(), key))
        .unwrap_or(0..0)
}

fn targets_of(manifest: &Table, dir: &Path, name: &str, edition_2015: bool) -> Vec<Target> {
    let mut targets = Vec::new();
    let mut add = |kind, root: PathBuf| {
        let root = normalize(&root);
        if is_file(&root) && !targets.iter().any(|t: &Target| t.root == root) {
            targets.push(Target { kind, root });
        }
    };
    let package = manifest.get("package").and_then(Value::as_table);
    let lib_path = manifest
        .get("lib")
        .and_then(Value::as_table)
        .and_then(|lib| lib.get("path"))
        .and_then(Value::as_str);
    add(TargetKind::Lib, dir.join(lib_path.unwrap_or("src/lib.rs")));
    match package.and_then(|p| p.get("build")) {
        Some(Value::String(path)) => add(TargetKind::Build, dir.join(path)),
        Some(Value::Boolean(false)) => {}
        _ => add(TargetKind::Build, dir.join("build.rs")),
    }
    for (key, kind, folder, auto) in [
        ("bin", TargetKind::Bin, "src/bin", "autobins"),
        ("test", TargetKind::Test, "tests", "autotests"),
        ("bench", TargetKind::Bench, "benches", "autobenches"),
        ("example", TargetKind::Example, "examples", "autoexamples"),
    ] {
        let declared: Vec<&Table> = manifest
            .get(key)
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_table).collect())
            .unwrap_or_default();
        for target in &declared {
            if let Some(path) = target.get("path").and_then(Value::as_str) {
                add(kind, dir.join(path));
            } else if let Some(target_name) = target.get("name").and_then(Value::as_str) {
                add(kind, dir.join(folder).join(format!("{target_name}.rs")));
                add(kind, dir.join(folder).join(target_name).join("main.rs"));
                if kind == TargetKind::Bin && target_name == name {
                    add(kind, dir.join("src/main.rs"));
                }
            }
        }
        let automatic = package
            .and_then(|p| p.get(auto))
            .and_then(Value::as_bool)
            .unwrap_or(!edition_2015 || declared.is_empty());
        if !automatic {
            continue;
        }
        if kind == TargetKind::Bin {
            add(kind, dir.join("src/main.rs"));
        }
        for (entry, _) in read_dir_sorted(&dir.join(folder)) {
            let path = dir.join(folder).join(&entry);
            if entry.ends_with(".rs") {
                add(kind, path);
            } else {
                add(kind, path.join("main.rs"));
            }
        }
    }
    targets
}

impl Workspace {
    pub fn load(root: &Path) -> Workspace {
        let mut workspace = Workspace {
            root: root.to_path_buf(),
            packages: Vec::new(),
            locked: HashMap::new(),
            locked_versions: HashMap::new(),
            patched: HashMap::new(),
            problems: Vec::new(),
            standalone: Vec::new(),
        };
        let root_path = root.join("Cargo.toml");
        let Some(root_manifest) = read_manifest(&root_path) else {
            return workspace;
        };
        let table = root_manifest
            .value
            .get("workspace")
            .and_then(Value::as_table);
        let shared = table
            .and_then(|w| w.get("dependencies"))
            .and_then(Value::as_table);
        let shared_edition = table
            .and_then(|w| w.get("package"))
            .and_then(Value::as_table)
            .and_then(|p| p.get("edition"))
            .and_then(Value::as_str);

        if let Ok(text) = std::fs::read_to_string(root.join("Cargo.lock")) {
            if let Ok(lock) = text.parse::<Table>() {
                let packages = lock.get("package").and_then(Value::as_array);
                for package in packages.into_iter().flatten() {
                    let Some(name) = package.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    workspace
                        .locked
                        .insert(normalize_crate_lib_name(name), name.to_string());
                    if let Some(version) = package.get("version").and_then(Value::as_str) {
                        workspace
                            .locked_versions
                            .entry(name.to_string())
                            .or_default()
                            .push(version.to_string());
                    }
                }
            }
        }
        if let Some(Value::Table(patches)) = root_manifest.value.get("patch") {
            for source in patches.values().filter_map(Value::as_table) {
                for (key, spec) in source {
                    let Some(path) = spec.get("path").and_then(Value::as_str) else {
                        continue;
                    };
                    let package = spec.get("package").and_then(Value::as_str).unwrap_or(key);
                    workspace
                        .patched
                        .insert(package.to_string(), resolve(root, path));
                }
            }
        }

        let excludes: Vec<PathBuf> = string_list(table.and_then(|w| w.get("exclude")))
            .iter()
            .map(|path| resolve(root, path))
            .collect();
        for dir in &excludes {
            if has_table(&dir.join("Cargo.toml"), "workspace") {
                workspace.standalone.push(dir.clone());
            }
        }

        let patterns = string_list(table.and_then(|w| w.get("members")));
        let mut queue: Vec<PathBuf> = Vec::new();
        if root_manifest.value.get("package").is_some() {
            queue.push(root.to_path_buf());
        }
        for pattern in &patterns {
            let glob = pattern.contains(['*', '?', '[']);
            for dir in expand_member(root, pattern) {
                let manifest = dir.join("Cargo.toml");
                if excludes.iter().any(|e| inside(e, &dir)) {
                    continue;
                }
                if is_file(&manifest) {
                    queue.push(dir);
                } else if !glob && !ignored(root, &manifest) {
                    workspace.problems.push(ManifestProblem {
                        file: root_path.clone(),
                        message_id: "missingWorkspaceMember",
                        message: format!(
                            "[workspace].members lists {pattern}, but {pattern}/Cargo.toml does not exist."
                        ),
                        span: locate(&root_manifest.text, &["workspace", "members", pattern]),
                    });
                }
            }
        }

        let mut seen: HashSet<PathBuf> = HashSet::new();
        // Root `[workspace.dependencies]` entries are only resolved once a member inherits them.
        let mut checked_shared: HashSet<String> = HashSet::new();
        while let Some(dir) = queue.pop() {
            if !seen.insert(dir.clone()) {
                continue;
            }
            let path = dir.join("Cargo.toml");
            let Some(manifest) = read_manifest(&path) else {
                continue;
            };
            let Some(name) = package_name(&manifest.value).map(str::to_owned) else {
                continue;
            };
            let package_table = manifest.value.get("package").and_then(Value::as_table);
            let edition = match package_table.and_then(|p| p.get("edition")) {
                Some(Value::String(edition)) => Some(edition.as_str()),
                Some(Value::Table(_)) => shared_edition,
                _ => None,
            };
            let edition_2015 = edition.is_none_or(|e| e == "2015");

            let mut features: HashSet<String> = manifest
                .value
                .get("features")
                .and_then(Value::as_table)
                .map(|t| t.keys().cloned().collect())
                .unwrap_or_default();
            features.insert("default".to_string());

            let mut deps = Vec::new();
            for (kind, table) in dependency_tables(&manifest.value) {
                for (key, spec) in table {
                    let inherited = spec.get("workspace") == Some(&Value::Boolean(true));
                    if spec.get("optional") == Some(&Value::Boolean(true)) {
                        features.insert(key.clone());
                    }
                    let (declared, base, shared_key) = if inherited {
                        match shared.and_then(|t| t.get(key)) {
                            Some(entry) => (entry, root, true),
                            None => {
                                workspace.problems.push(ManifestProblem {
                                    file: path.clone(),
                                    message_id: "missingWorkspaceDependency",
                                    message: format!(
                                        "{key} is inherited with workspace = true, but [workspace.dependencies] in {} has no {key}.",
                                        relative(&dir, &root_path)
                                    ),
                                    span: locate_dependency(&manifest.text, key),
                                });
                                deps.push(Dep {
                                    key: key.clone(),
                                    package: key.clone(),
                                    renamed: false,
                                    kind,
                                    dir: None,
                                });
                                continue;
                            }
                        }
                    } else {
                        (spec, dir.as_path(), false)
                    };
                    let renamed = declared.get("package").and_then(Value::as_str);
                    let package = renamed.unwrap_or(key).to_string();
                    let target = declared
                        .get("path")
                        .and_then(Value::as_str)
                        .map(|p| resolve(base, p));
                    if let Some(target) = &target {
                        if !shared_key || checked_shared.insert(key.clone()) {
                            let (file, span) = if shared_key {
                                (
                                    root_path.clone(),
                                    locate(
                                        &root_manifest.text,
                                        &["workspace", "dependencies", key],
                                    ),
                                )
                            } else {
                                (path.clone(), locate_dependency(&manifest.text, key))
                            };
                            let written =
                                declared.get("path").and_then(Value::as_str).unwrap_or("");
                            let target_manifest = target.join("Cargo.toml");
                            match read_manifest(&target_manifest) {
                                None if !is_file(&target_manifest) => {
                                    if !ignored(root, &target_manifest) {
                                        workspace.problems.push(ManifestProblem {
                                            file,
                                            message_id: "missingDependencyPath",
                                            message: format!(
                                                "{key} points at path \"{written}\", which has no Cargo.toml."
                                            ),
                                            span,
                                        });
                                    }
                                }
                                None => {}
                                Some(found) => match package_name(&found.value) {
                                    Some(actual) if actual != package => {
                                        workspace.problems.push(ManifestProblem {
                                            file,
                                            message_id: "wrongDependencyName",
                                            message: format!(
                                                "{key} expects a package named {package} at path \"{written}\", but that package is named {actual}."
                                            ),
                                            span,
                                        });
                                    }
                                    _ => {}
                                },
                            }
                        }
                        // Cargo treats path dependencies inside the workspace as members.
                        if inside(root, target)
                            && !excludes.iter().any(|e| inside(e, target))
                            && !segments(&relative(root, target))
                                .iter()
                                .any(|s| s == "node_modules" || s == "target" || s.starts_with('.'))
                            && is_file(&target.join("Cargo.toml"))
                            && !has_table(&target.join("Cargo.toml"), "workspace")
                        {
                            queue.push(target.clone());
                        }
                    }
                    deps.push(Dep {
                        key: key.clone(),
                        package,
                        renamed: renamed.is_some(),
                        kind,
                        dir: target,
                    });
                }
            }

            workspace.packages.push(Package {
                targets: targets_of(&manifest.value, &dir, &name, edition_2015),
                lib_name: lib_name(&manifest.value).unwrap_or_else(|| name.clone()),
                manifest: path,
                dir,
                name,
                edition_2015,
                features,
                deps,
            });
        }
        workspace.packages.sort_by(|a, b| a.dir.cmp(&b.dir));
        workspace
    }
}

/// Packages whose library is not named after them.
const RENAMED_LIBRARIES: [(&str, &str); 6] = [
    ("md-5", "md5"),
    ("new_debug_unreachable", "debug_unreachable"),
    ("rust-crypto", "crypto"),
    ("rust-ini", "ini"),
    ("sha-1", "sha1"),
    ("xml-rs", "xml"),
];

fn cargo_home() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("CARGO_HOME") {
        return Some(PathBuf::from(home));
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo"))
}

impl Workspace {
    /// The names code may write for `dep`, and whether they were read from its manifest. Looked up only when a finding depends on it, because a
    /// registry package's library name lives in its downloaded manifest.
    pub fn extern_names(&self, dep: &Dep) -> (Vec<String>, bool) {
        let key = normalize_crate_lib_name(&dep.key);
        if dep.renamed {
            return (vec![key], true);
        }
        let mut verified = false;
        let mut names = vec![key];
        let local = dep
            .dir
            .clone()
            .or_else(|| self.patched.get(&dep.package).cloned());
        if let Some(dir) = local {
            if let Some(name) =
                read_manifest(&dir.join("Cargo.toml")).and_then(|m| lib_name(&m.value))
            {
                return (vec![name], true);
            }
        }
        for (package, library) in RENAMED_LIBRARIES {
            if package == dep.package {
                names.push(library.to_string());
            }
        }
        if let (Some(home), Some(versions)) = (cargo_home(), self.locked_versions.get(&dep.package))
        {
            for (registry, _) in read_dir_sorted(&home.join("registry/src")) {
                for version in versions {
                    let manifest = home
                        .join("registry/src")
                        .join(&registry)
                        .join(format!("{}-{version}", dep.package))
                        .join("Cargo.toml");
                    if let Some(name) = read_manifest(&manifest).and_then(|m| lib_name(&m.value)) {
                        verified = true;
                        if !names.contains(&name) {
                            names.push(name);
                        }
                    }
                }
            }
        }
        (names, verified)
    }
}
