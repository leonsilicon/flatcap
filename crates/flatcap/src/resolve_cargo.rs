//! A Cargo workspace as the resolution rules see it: members, their targets and dependencies, the
//! crate names in Cargo.lock, and the dependency declarations Cargo itself would refuse.

use crate::disk::{read_text, CargoToml, Disk, Kind};
use crate::paths::*;
use crate::rust::normalize_crate_lib_name;
use dashmap::DashMap;
use ignore::gitignore::GitignoreBuilder;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use toml::de::{DeTable, DeValue};
use toml::{Table, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DepKind {
    Normal,
    Dev,
    Build,
}

/// The dependency tables that name a crate, one bit per `DepKind`.
#[derive(Debug, Clone, Copy, Default)]
pub struct DepKinds(u8);

impl DepKinds {
    pub fn add(&mut self, kind: DepKind) {
        self.0 |= 1 << kind as u8;
    }

    pub fn has(self, kind: DepKind) -> bool {
        self.0 & (1 << kind as u8) != 0
    }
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

pub struct Workspace<'a> {
    pub disk: &'a Disk,
    pub root: PathBuf,
    pub packages: Vec<Package>,
    /// Normalized library name to index in `packages`.
    members: HashMap<String, usize>,
    /// Normalized name to package name, for every package in Cargo.lock.
    locked: HashMap<String, String>,
    locked_versions: HashMap<String, Vec<String>>,
    /// Package name to directory, for `[patch]` entries with a path.
    pub patched: HashMap<String, PathBuf>,
    pub problems: Vec<ManifestProblem>,
    /// Directories in `[workspace].exclude` that are workspaces of their own.
    pub standalone: Vec<PathBuf>,
    /// Where Cargo unpacks registry packages.
    registries: OnceLock<Vec<PathBuf>>,
    /// Package name to its library's names, from the registries.
    registry_names: DashMap<String, Vec<String>>,
}

fn is_workspace(disk: &Disk, dir: &Path) -> bool {
    disk.cargo(dir)
        .is_some_and(|m| m.table.get("workspace").is_some_and(Value::is_table))
}

/// The root of the Cargo workspace `start` belongs to: the nearest manifest with `[workspace]`, or the
/// nearest package when no workspace encloses it.
pub fn workspace_root(disk: &Disk, start: &Path) -> Option<PathBuf> {
    let mut package = None;
    let mut dir = Some(start);
    while let Some(current) = dir {
        if disk.has_file(current, "Cargo.toml") {
            if is_workspace(disk, current) {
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
pub fn ignored(disk: &Disk, root: &Path, path: &Path) -> bool {
    let mut dirs: Vec<&Path> = path
        .ancestors()
        .skip(1)
        .take_while(|dir| inside(root, dir))
        .collect();
    dirs.reverse();
    for dir in dirs {
        if !disk.has_file(dir, ".gitignore") {
            continue;
        }
        let mut builder = GitignoreBuilder::new(dir);
        builder.add(dir.join(".gitignore"));
        let Ok(matcher) = builder.build() else {
            continue;
        };
        if inside(dir, path) && matcher.matched_path_or_any_parents(path, false).is_ignore() {
            return true;
        }
    }
    false
}

pub fn expand_member(disk: &Disk, root: &Path, pattern: &str) -> Vec<PathBuf> {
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
                for entry in disk.list(dir).iter() {
                    let name = &*entry.name;
                    let path = dir.join(name);
                    if entry.kind != Kind::File
                        && !name.starts_with('.')
                        && matcher.is_match(name)
                        && disk.is_dir(&path)
                    {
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

/// The targets Cargo has for a package, in the order it lists them.
pub(crate) fn targets_of(
    disk: &Disk,
    manifest: &Table,
    dir: &Path,
    name: &str,
    edition_2015: bool,
) -> Vec<Target> {
    let mut targets = Vec::new();
    let mut add = |kind, root: PathBuf| {
        let root = normalize(&root);
        if disk.is_file(&root) && !targets.iter().any(|t: &Target| t.root == root) {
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
        let folder = dir.join(folder);
        if !disk.is_dir(&folder) {
            continue;
        }
        for entry in disk.list(&folder).iter() {
            let path = folder.join(&*entry.name);
            if entry.name.ends_with(".rs") {
                add(kind, path);
            } else {
                add(kind, path.join("main.rs"));
            }
        }
    }
    targets
}

/// Every package of a Cargo.lock as name and version. Cargo writes the file, one key to a line.
fn locked_packages(text: &str) -> Vec<(&str, Option<&str>)> {
    let mut packages: Vec<(&str, Option<&str>)> = Vec::new();
    // Whether the current table is a `[[package]]`, and has had its name.
    let (mut package, mut named) = (false, false);
    for line in text.lines() {
        if line.starts_with('[') {
            package = line.trim_end() == "[[package]]";
            named = false;
        } else if package {
            let value = |key: &str| {
                line.strip_prefix(key)?
                    .trim_start()
                    .strip_prefix('=')?
                    .trim()
                    .strip_prefix('"')?
                    .strip_suffix('"')
            };
            if let Some(name) = value("name") {
                packages.push((name, None));
                named = true;
            } else if let (true, Some(version)) = (named, value("version")) {
                if let Some(last) = packages.last_mut() {
                    last.1 = Some(version);
                }
            }
        }
    }
    packages
}

/// One path dependency of a package, still to be checked against what is at that path.
struct PathDep {
    key: String,
    package: String,
    written: String,
    target: PathBuf,
    /// Declared in the root's `[workspace.dependencies]`.
    shared: bool,
}

struct Member {
    package: Package,
    manifest: Arc<CargoToml>,
    paths: Vec<PathDep>,
    problems: Vec<ManifestProblem>,
}

/// What the root manifest shares with its members.
struct Shared<'a> {
    disk: &'a Disk,
    root: &'a Path,
    dependencies: Option<&'a Table>,
    edition: Option<&'a str>,
}

impl Shared<'_> {
    /// Reads the package in `dir`. `None` when its manifest does not parse or has no `[package]` name.
    fn member(&self, dir: PathBuf) -> Option<Member> {
        let manifest = self.disk.cargo(&dir)?;
        let table = &manifest.table;
        let name = package_name(table)?.to_owned();
        let path = dir.join("Cargo.toml");
        let edition = match table
            .get("package")
            .and_then(Value::as_table)
            .and_then(|p| p.get("edition"))
        {
            Some(Value::String(edition)) => Some(edition.as_str()),
            Some(Value::Table(_)) => self.edition,
            _ => None,
        };
        let edition_2015 = edition.is_none_or(|e| e == "2015");

        let mut features: HashSet<String> = table
            .get("features")
            .and_then(Value::as_table)
            .map(|t| t.keys().cloned().collect())
            .unwrap_or_default();
        features.insert("default".to_string());

        let mut deps = Vec::new();
        let mut paths = Vec::new();
        let mut problems = Vec::new();
        for (kind, table) in dependency_tables(table) {
            for (key, spec) in table {
                let inherited = spec.get("workspace") == Some(&Value::Boolean(true));
                if spec.get("optional") == Some(&Value::Boolean(true)) {
                    features.insert(key.clone());
                }
                let (declared, base) = if inherited {
                    match self.dependencies.and_then(|t| t.get(key)) {
                        Some(entry) => (entry, self.root),
                        None => {
                            problems.push(ManifestProblem {
                                file: path.clone(),
                                message_id: "missingWorkspaceDependency",
                                message: format!(
                                    "{key} is inherited with workspace = true, but [workspace.dependencies] in {} has no {key}.",
                                    relative(&dir, &self.root.join("Cargo.toml"))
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
                    (spec, dir.as_path())
                };
                let renamed = declared.get("package").and_then(Value::as_str);
                let package = renamed.unwrap_or(key).to_string();
                let written = declared.get("path").and_then(Value::as_str);
                let target = written.map(|p| resolve(base, p));
                if let (Some(written), Some(target)) = (written, &target) {
                    paths.push(PathDep {
                        key: key.clone(),
                        package: package.clone(),
                        written: written.to_string(),
                        target: target.clone(),
                        shared: inherited,
                    });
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
        Some(Member {
            package: Package {
                targets: targets_of(self.disk, table, &dir, &name, edition_2015),
                lib_name: lib_name(table).unwrap_or_else(|| name.clone()),
                manifest: path,
                dir,
                name,
                edition_2015,
                features,
                deps,
            },
            manifest,
            paths,
            problems,
        })
    }
}

impl<'a> Workspace<'a> {
    pub fn load(root: &Path, disk: &'a Disk) -> Workspace<'a> {
        let mut workspace = Workspace {
            disk,
            root: root.to_path_buf(),
            packages: Vec::new(),
            members: HashMap::new(),
            locked: HashMap::new(),
            locked_versions: HashMap::new(),
            patched: HashMap::new(),
            problems: Vec::new(),
            standalone: Vec::new(),
            registries: OnceLock::new(),
            registry_names: DashMap::new(),
        };
        let root_path = root.join("Cargo.toml");
        let (manifest, _) = rayon::join(
            || disk.cargo(root),
            || {
                read_text(&root.join("Cargo.lock"), |text| {
                    for (name, version) in locked_packages(text) {
                        workspace
                            .locked
                            .insert(normalize_crate_lib_name(name), name.to_string());
                        if let Some(version) = version {
                            workspace
                                .locked_versions
                                .entry(name.to_string())
                                .or_default()
                                .push(version.to_string());
                        }
                    }
                })
            },
        );
        let Some(root_manifest) = manifest else {
            return workspace;
        };
        let table = root_manifest
            .table
            .get("workspace")
            .and_then(Value::as_table);
        let shared = Shared {
            disk,
            root,
            dependencies: table
                .and_then(|w| w.get("dependencies"))
                .and_then(Value::as_table),
            edition: table
                .and_then(|w| w.get("package"))
                .and_then(Value::as_table)
                .and_then(|p| p.get("edition"))
                .and_then(Value::as_str),
        };

        if let Some(Value::Table(patches)) = root_manifest.table.get("patch") {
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
            if is_workspace(disk, dir) {
                workspace.standalone.push(dir.clone());
            }
        }

        let patterns = string_list(table.and_then(|w| w.get("members")));
        let mut wave: Vec<PathBuf> = Vec::new();
        if root_manifest.table.get("package").is_some() {
            wave.push(root.to_path_buf());
        }
        let expanded: Vec<Vec<(PathBuf, bool)>> = patterns
            .par_iter()
            .map(|pattern| {
                expand_member(disk, root, pattern)
                    .into_iter()
                    .filter(|dir| !excludes.iter().any(|e| inside(e, dir)))
                    .map(|dir| {
                        // One listing answers what would otherwise be a question per target.
                        disk.list(&dir);
                        let found = disk.has_file(&dir, "Cargo.toml");
                        (dir, found)
                    })
                    .collect()
            })
            .collect();
        for (pattern, dirs) in patterns.iter().zip(expanded) {
            let glob = pattern.contains(['*', '?', '[']);
            for (dir, found) in dirs {
                if found {
                    wave.push(dir);
                } else if !glob && !ignored(disk, root, &dir.join("Cargo.toml")) {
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
        // Path dependencies that were looked at as possible members.
        let mut followed: HashSet<PathBuf> = HashSet::new();
        // Members lead to more members through path dependencies, one wave after another.
        while !wave.is_empty() {
            wave.retain(|dir| seen.insert(dir.clone()));
            let members: Vec<Member> = wave
                .into_par_iter()
                .filter_map(|dir| shared.member(dir))
                .collect();
            wave = Vec::new();
            for member in members {
                workspace.problems.extend(member.problems);
                for dep in &member.paths {
                    if !dep.shared || checked_shared.insert(dep.key.clone()) {
                        let problem = check_path(disk, root, dep, || {
                            if dep.shared {
                                (
                                    root_path.clone(),
                                    locate(
                                        &root_manifest.text,
                                        &["workspace", "dependencies", &dep.key],
                                    ),
                                )
                            } else {
                                (
                                    member.package.manifest.clone(),
                                    locate_dependency(&member.manifest.text, &dep.key),
                                )
                            }
                        });
                        workspace.problems.extend(problem);
                    }
                    // Cargo treats path dependencies inside the workspace as members.
                    let target = &dep.target;
                    if !seen.contains(target)
                        && followed.insert(target.clone())
                        && inside(root, target)
                        && !excludes.iter().any(|e| inside(e, target))
                        && !segments(&relative(root, target))
                            .any(|s| s == "node_modules" || s == "target" || s.starts_with('.'))
                        && disk.has_file(target, "Cargo.toml")
                        && !is_workspace(disk, target)
                    {
                        wave.push(target.clone());
                    }
                }
                workspace.packages.push(member.package);
            }
        }
        workspace.packages.sort_by(|a, b| a.dir.cmp(&b.dir));
        for (index, package) in workspace.packages.iter().enumerate() {
            workspace
                .members
                .entry(normalize_crate_lib_name(&package.lib_name))
                .or_insert(index);
        }
        workspace
    }

    /// The package behind the crate name `name`, when a crate of that name exists at all.
    pub fn crate_named(&self, name: &str) -> Option<&str> {
        match self.members.get(name) {
            Some(index) => Some(&self.packages[*index].name),
            None => self.locked.get(name).map(String::as_str),
        }
    }
}

/// What is wrong with the package at the path of a dependency. `at` finds where it is declared.
fn check_path(
    disk: &Disk,
    root: &Path,
    dep: &PathDep,
    at: impl FnOnce() -> (PathBuf, Range<usize>),
) -> Option<ManifestProblem> {
    let PathDep {
        key,
        package,
        written,
        target,
        ..
    } = dep;
    let (message_id, message) = match disk.cargo(target) {
        None => {
            let manifest = target.join("Cargo.toml");
            if disk.is_file(&manifest) || ignored(disk, root, &manifest) {
                return None;
            }
            (
                "missingDependencyPath",
                format!("{key} points at path \"{written}\", which has no Cargo.toml."),
            )
        }
        Some(found) => {
            let actual = package_name(&found.table).filter(|actual| actual != package)?;
            (
                "wrongDependencyName",
                format!(
                    "{key} expects a package named {package} at path \"{written}\", but that package is named {actual}."
                ),
            )
        }
    };
    let (file, span) = at();
    Some(ManifestProblem {
        file,
        message_id,
        message,
        span,
    })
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

impl Workspace<'_> {
    /// The names code may write for each dependency of `package`, as far as the workspace itself tells:
    /// a registry package's library may have a name that only `extern_names` finds.
    pub fn plain_names(&self, package: &Package) -> HashMap<String, DepKinds> {
        let mut names: HashMap<String, DepKinds> = HashMap::with_capacity(package.deps.len());
        for dep in &package.deps {
            let mut add = |name: String| names.entry(name).or_default().add(dep.kind);
            if dep.dir.is_none() {
                add(normalize_crate_lib_name(&dep.key));
            } else {
                for name in self.extern_names(dep).0 {
                    add(name);
                }
            }
        }
        names
    }

    /// The names code may write for `dep`, and whether they were read from its manifest. Looked up only
    /// when a finding depends on it, because a registry package's library name lives in its downloaded
    /// manifest.
    pub fn extern_names(&self, dep: &Dep) -> (Vec<String>, bool) {
        let key = normalize_crate_lib_name(&dep.key);
        if dep.renamed {
            return (vec![key], true);
        }
        if let Some(dir) = dep.dir.as_ref().or_else(|| self.patched.get(&dep.package)) {
            if let Some(name) = self.disk.cargo(dir).and_then(|m| lib_name(&m.table)) {
                return (vec![name], true);
            }
        }
        let mut names = vec![key];
        for (package, library) in RENAMED_LIBRARIES {
            if package == dep.package {
                names.push(library.to_string());
            }
        }
        let read = self.registry_names(&dep.package);
        let verified = !read.is_empty();
        for name in read {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        (names, verified)
    }

    /// The library names of a registry package's downloaded manifests, one per locked version.
    fn registry_names(&self, package: &str) -> Vec<String> {
        if let Some(found) = self.registry_names.get(package) {
            return found.clone();
        }
        let registries = self.registries.get_or_init(|| {
            let Some(sources) = cargo_home().map(|home| home.join("registry/src")) else {
                return Vec::new();
            };
            std::fs::read_dir(sources)
                .map(|entries| entries.filter_map(|e| Some(e.ok()?.path())).collect())
                .unwrap_or_default()
        });
        let mut names = Vec::new();
        for version in self.locked_versions.get(package).into_iter().flatten() {
            for registry in registries {
                let manifest = registry
                    .join(format!("{package}-{version}"))
                    .join("Cargo.toml");
                let name = read_text(&manifest, |text| {
                    text.parse::<Table>().ok().as_ref().and_then(lib_name)
                });
                if let Some(name) = name.flatten() {
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
            }
        }
        self.registry_names
            .insert(package.to_string(), names.clone());
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_packages_of_a_lock_file() {
        let text = "# @generated\nversion = 4\n\n[[package]]\nname = \"a\"\nversion = \"1.0.0\"\n\
                    dependencies = [\n \"b 2.0.0\",\n]\n\n[[package]]\r\nname = \"b\"\r\n\
                    version = \"2.0.0\"\r\n\n[[patch.unused]]\nname = \"c\"\nversion = \"3.0.0\"\n\n\
                    [metadata]\nname = \"d\"\n";
        assert_eq!(
            locked_packages(text),
            [("a", Some("1.0.0")), ("b", Some("2.0.0"))]
        );
    }
}
