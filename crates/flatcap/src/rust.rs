//! Rust package rules, and the workspace scan that `package-manifest` shares between files.

use crate::crates::PARTS;
use crate::disk::{Disk, Kind, PackageInfo};
use crate::paths::*;
use crate::resolve::module_files;
use crate::resolve_cargo::{targets_of, TargetKind};
use crate::switches::APPS;
use crate::workspace::{unmarked, Root};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use toml::{Table, Value};

const SKIP_WALK_DIRS: [&str; 7] = [
    "node_modules",
    "dist",
    "build",
    "coverage",
    "+",
    "@assets",
    "generated",
];
const FORBIDDEN_PACKAGE_DIRS: [&str; 4] = ["tests", "benches", "examples", "crates"];
const DEPENDENCY_TABLE_KEYS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];

pub fn normalize_crate_lib_name(name: &str) -> String {
    name.replace('-', "_")
}

fn is_skipped_dir_name(name: &str) -> bool {
    SKIP_WALK_DIRS.contains(&name) || (name.starts_with('.') && name != ".")
}

pub fn has_package_cargo(disk: &Disk, dir: &Path) -> bool {
    disk.has_file(dir, "Cargo.toml")
}

/// The entry file of a Rust package's library where flatcap generates the manifests.
pub fn rust_entry(root: &Root, dir: &Path) -> Option<PathBuf> {
    let entry = root.settings.rust_entry_path.as_deref().unwrap_or("+.rs");
    Some(dir.join(normalize_manifest_path(entry))).filter(|file| root.disk.is_file(file))
}

/// Whether a package holds Rust code. With `crate` set it says so in package.json, or by its entry
/// file, and otherwise by its Cargo.toml.
pub fn is_rust_package(root: &Root, info: &PackageInfo) -> bool {
    has_package_cargo(root.disk, &info.dir)
        || (root.settings.shared_crate.is_some()
            && (info.field("cargo").is_some() || rust_entry(root, &info.dir).is_some()))
}

pub fn crate_name_separator(root: &Root) -> &'static str {
    if root.settings.crate_name_separator.as_deref() == Some("_") {
        "_"
    } else {
        "-"
    }
}

pub fn expected_crate_name(root: &Root, dir: &Path) -> String {
    let path = relative(&root.packages, dir);
    let mut parts: Vec<&str> = segments(&path).map(unmarked).collect();
    if let Some(prefix) = &root.settings.crate_owner_prefix {
        let prefix = prefix.replace('\\', "/");
        let prefix: Vec<&str> = segments(&prefix).collect();
        if parts.starts_with(&prefix) {
            parts.drain(..prefix.len());
        }
    }
    parts.join(crate_name_separator(root))
}

#[derive(Debug, Clone)]
pub struct WorkspaceCrate {
    pub key: String,
    pub path: String,
    pub package_dir: PathBuf,
    pub expected_name: String,
    pub crate_name: String,
    pub package_rename: Option<String>,
}

#[derive(Debug, Clone)]
pub enum RootEntry {
    Catalog,
    ExternalPath,
    WorkspaceCrate(WorkspaceCrate),
}

#[derive(Debug, Default)]
pub struct RootCatalog {
    pub keys: HashSet<String>,
    pub entries: HashMap<String, RootEntry>,
    pub workspace_crates: Vec<WorkspaceCrate>,
    /// `[workspace].exclude`.
    pub excludes: HashSet<String>,
}

fn classify_workspace_dependency(root: &Root, key: &str, spec: &Value) -> RootEntry {
    let Value::Table(spec) = spec else {
        return RootEntry::Catalog;
    };
    let Some(Value::String(path)) = spec.get("path") else {
        return RootEntry::Catalog;
    };
    let package_dir = resolve(&root.dir, path);
    let rel = root.relative(&package_dir);
    if !inside(&root.packages, &package_dir) {
        return RootEntry::ExternalPath;
    }
    let expected_name = expected_crate_name(root, &package_dir);
    let package_rename = spec
        .get("package")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let crate_name = package_rename.clone().unwrap_or_else(|| key.to_string());
    RootEntry::WorkspaceCrate(WorkspaceCrate {
        key: key.to_string(),
        path: rel,
        package_dir,
        expected_name,
        crate_name,
        package_rename,
    })
}

pub fn build_root_workspace_catalog(root: &Root) -> RootCatalog {
    let root_cargo = root.disk.cargo(&root.dir);
    let table = root_cargo
        .as_ref()
        .and_then(|c| c.table.get("workspace"))
        .and_then(Value::as_table)
        .and_then(|w| w.get("dependencies"))
        .and_then(Value::as_table);
    let mut catalog = RootCatalog::default();
    if let Some(table) = table {
        for (key, spec) in table {
            catalog.keys.insert(key.clone());
            let entry = classify_workspace_dependency(root, key, spec);
            if let RootEntry::WorkspaceCrate(c) = &entry {
                catalog.workspace_crates.push(c.clone());
            }
            catalog.entries.insert(key.clone(), entry);
        }
    }
    let excludes = root_cargo
        .as_ref()
        .and_then(|c| c.table.get("workspace"))
        .and_then(Value::as_table)
        .and_then(|w| w.get("exclude"));
    catalog.excludes = workspace_path_list(excludes)
        .iter()
        .map(|s| normalize_manifest_path(s))
        .collect();
    catalog
}

fn is_rust_flatcap_package(disk: &Disk, dir: &Path) -> bool {
    disk.has(dir, "Cargo.toml") && disk.has(dir, "package.json")
}

fn normalize_manifest_path(value: &str) -> String {
    let mut s = value.replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    s.trim_end_matches('/').to_string()
}

fn workspace_path_list(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        Some(Value::String(s)) => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn is_standalone_workspace_package(
    root: &Root,
    catalog: &RootCatalog,
    dir: &Path,
    cargo: &Table,
) -> bool {
    cargo.get("workspace").is_some_and(Value::is_table)
        && catalog.excludes.contains(&root.relative(dir))
}

#[derive(Debug, Clone)]
pub struct CrateEntry {
    pub info: Arc<PackageInfo>,
    pub crate_name: String,
}

#[derive(Debug, Default)]
pub struct CrateIndex {
    pub index: HashMap<String, CrateEntry>,
    pub collisions: HashMap<String, Vec<CrateEntry>>,
}

fn crate_entry(root: &Root, info: &Arc<PackageInfo>) -> Option<CrateEntry> {
    let cargo = root.disk.cargo(&info.dir)?;
    let crate_name = cargo
        .table
        .get("package")?
        .as_table()?
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| expected_crate_name(root, &info.dir));
    Some(CrateEntry {
        info: info.clone(),
        crate_name,
    })
}

pub fn build_crate_index(
    root: &Root,
    packages: &[Arc<PackageInfo>],
    catalog: &RootCatalog,
) -> CrateIndex {
    let mut out = CrateIndex::default();
    let entries: Vec<CrateEntry> = packages
        .par_iter()
        .filter_map(|info| crate_entry(root, info))
        .collect();
    let found: HashSet<&Path> = packages.iter().map(|info| info.dir.as_path()).collect();
    // The root manifest may name a crate that Git ignores, such as a generated one.
    let named = catalog
        .workspace_crates
        .iter()
        .filter(|entry| !found.contains(entry.package_dir.as_path()))
        .filter(|entry| is_rust_flatcap_package(root.disk, &entry.package_dir))
        .filter_map(|entry| crate_entry(root, &root.disk.package(&entry.package_dir)));
    for entry in entries.into_iter().chain(named) {
        let lib = normalize_crate_lib_name(&entry.crate_name);
        out.index.insert(lib.clone(), entry.clone());
        out.collisions.entry(lib).or_default().push(entry);
    }
    out
}

fn crate_restriction(
    root: &Root,
    importer_dir: &Path,
    crate_name: &str,
    crates: &CrateIndex,
) -> Option<String> {
    let lib = normalize_crate_lib_name(crate_name);
    let target = crates.index.get(&lib)?;
    let parent = protected_parent(root, &root.disk.package(importer_dir), &target.info)?;
    Some(format!(
        "rust dependency {crate_name} is protected to {parent} and its descendants"
    ))
}

/// The package that a `_` folder protects `target` to, when `importer` is not inside it.
pub fn protected_parent(
    root: &Root,
    importer: &PackageInfo,
    target: &PackageInfo,
) -> Option<String> {
    let target_name = target.name.as_deref()?;
    let after = &target_name[target_name.find('/').map(|i| i + 1).unwrap_or(0)..];
    let parts: Vec<&str> = after.split('.').collect();
    for index in 0..parts.len() {
        if !parts[index].starts_with('_') {
            continue;
        }
        let parent = format!("{}{}", root.scope_prefix, parts[..index].join("."));
        let allowed = importer
            .name
            .as_deref()
            .is_some_and(|n| n == parent || n.starts_with(&format!("{parent}.")));
        if root.detached(&importer.dir) || !allowed {
            return Some(parent);
        }
    }
    None
}

fn declared_test_bench_paths(cargo: &Table) -> Vec<String> {
    let mut paths: Vec<String> = Vec::new();
    for key in ["test", "bench"] {
        let Some(entries) = cargo.get(key) else {
            continue;
        };
        let list: Vec<&Value> = match entries {
            Value::Array(items) => items.iter().collect(),
            other => vec![other],
        };
        for entry in list {
            if let Some(path) = entry
                .as_table()
                .and_then(|t| t.get("path"))
                .and_then(Value::as_str)
            {
                let path = path.replace('\\', "/");
                if !paths.contains(&path) {
                    paths.push(path);
                }
            }
        }
    }
    paths
}

/// Which of a package's files no target compiles, not even as a module, so that tests in them never run. It names
/// no file at all when the package has a `mod` that cannot be followed for certain.
fn uncompiled(disk: &Disk, cargo: &Table, dir: &Path, mut files: Vec<PathBuf>) -> Vec<PathBuf> {
    // Whatever a build script includes is not tested either.
    let targets = targets_of(disk, cargo, dir, "", false).into_iter();
    for target in targets.filter(|target| target.kind != TargetKind::Build) {
        if files.is_empty() {
            break;
        }
        let (compiled, sure) = module_files(disk, &target.root);
        if !sure {
            return Vec::new();
        }
        files.retain(|file| !compiled.iter().any(|(path, _)| path == file));
    }
    files
}

const ROOT_RUST_SKIP_DIRS: [&str; 13] = [
    "node_modules",
    "dist",
    "build",
    "coverage",
    "target",
    "__tests__",
    "generated",
    "android",
    "ios",
    "apple",
    "+",
    "components",
    "_components",
];

fn parent_dir(normalized_rel: &str) -> &str {
    match normalized_rel.rfind('/') {
        Some(idx) => &normalized_rel[..idx],
        None => "",
    }
}

fn declared_lib_path(cargo: &Table) -> Option<String> {
    cargo
        .get("lib")
        .and_then(Value::as_table)
        .and_then(|t| t.get("path"))
        .and_then(Value::as_str)
        .map(normalize_manifest_path)
}

fn declared_bin_tables(cargo: &Table) -> Vec<&Table> {
    match cargo.get("bin") {
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_table).collect(),
        Some(Value::Table(t)) => vec![t],
        _ => Vec::new(),
    }
}

fn declared_bin_paths(cargo: &Table) -> Vec<String> {
    declared_bin_tables(cargo)
        .into_iter()
        .filter_map(|t| t.get("path").and_then(Value::as_str))
        .map(normalize_manifest_path)
        .collect()
}

fn has_declared_target_under_src(cargo: &Table) -> bool {
    let is_under_src = |p: &str| p == "src" || p.starts_with("src/");
    if declared_bin_paths(cargo).iter().any(|p| is_under_src(p)) {
        return true;
    }
    if declared_test_bench_paths(cargo)
        .iter()
        .map(|p| normalize_manifest_path(p))
        .any(|p| is_under_src(&p))
    {
        return true;
    }
    if let Some(examples) = cargo.get("example") {
        let list: Vec<&Value> = match examples {
            Value::Array(items) => items.iter().collect(),
            other => vec![other],
        };
        for entry in list {
            if let Some(p) = entry
                .as_table()
                .and_then(|t| t.get("path"))
                .and_then(Value::as_str)
            {
                if is_under_src(&normalize_manifest_path(p)) {
                    return true;
                }
            }
        }
    }
    if let Some(build) = cargo
        .get("package")
        .and_then(Value::as_table)
        .and_then(|p| p.get("build"))
        .and_then(Value::as_str)
    {
        if is_under_src(&normalize_manifest_path(build)) {
            return true;
        }
    }
    false
}

fn is_root_rust_skipped_dir(name: &str) -> bool {
    ROOT_RUST_SKIP_DIRS.contains(&name) || name.starts_with('.') || name.starts_with('@')
}

/// Whether a directory is a package of its own, which its parent's layout does not cover.
fn is_nested_package(disk: &Disk, dir: &Path) -> bool {
    disk.has(dir, "package.json") || disk.has(dir, "Cargo.toml")
}

fn dir_contains_rs_files(disk: &Disk, dir: &Path) -> bool {
    disk.list(dir).iter().any(|entry| {
        if entry.kind != Kind::Dir {
            return entry.name.ends_with(".rs");
        }
        if entry.ignored || is_root_rust_skipped_dir(&entry.name) {
            return false;
        }
        let child = dir.join(&*entry.name);
        !is_nested_package(disk, &child) && dir_contains_rs_files(disk, &child)
    })
}

fn scan_flat_rust_dir(
    disk: &Disk,
    dir: &Path,
    source_dir: &str,
    allow_subfolders: bool,
    problems: &mut Vec<String>,
) -> Option<bool> {
    let target_dir = dir.join(source_dir);
    if !disk.exists(&target_dir) {
        problems.push(format!(
            "rust package must have a flat {source_dir}/ directory"
        ));
        return None;
    }
    let mut flat = true;
    for entry in disk.list(&target_dir).iter() {
        let name = &*entry.name;
        if entry.kind == Kind::Dir {
            flat = false;
            if !allow_subfolders {
                problems.push(format!(
                    "rust {source_dir}/ must be flat; remove subdirectory {source_dir}/{name}"
                ));
            }
        } else if !name.ends_with(".rs") && name != ".gitkeep" {
            problems.push(format!(
                "rust {source_dir}/ may only contain .rs files; remove {source_dir}/{name}"
            ));
        }
    }
    Some(flat)
}

fn scan_root_rust_dir(
    disk: &Disk,
    dir: &Path,
    cargo: &Table,
    allow_subfolders: bool,
    problems: &mut Vec<String>,
) -> bool {
    if disk.has(dir, "src") && !has_declared_target_under_src(cargo) {
        problems.push("remove src/; Rust sources live at the package root".to_string());
    }
    let mut flat = true;
    for entry in disk.list(dir).dirs() {
        let name = &*entry.name;
        if entry.ignored || name == "src" || is_root_rust_skipped_dir(name) {
            continue;
        }
        let child = dir.join(name);
        if !is_nested_package(disk, &child) && dir_contains_rs_files(disk, &child) {
            flat = false;
            if !allow_subfolders {
                problems.push(format!(
                    "rust sources must be flat; remove subdirectory {name}"
                ));
            }
        }
    }
    flat
}

fn scan_src_rust(
    disk: &Disk,
    dir: &Path,
    cargo: &Table,
    cargo_rel: &str,
    path_key: &str,
    allow_subfolders: bool,
    problems: &mut Vec<String>,
) {
    let bin_tables = declared_bin_tables(cargo);
    let bin_paths = declared_bin_paths(cargo);

    if let Some(lib_path) = declared_lib_path(cargo) {
        if !disk.is_file(&dir.join(&lib_path)) {
            problems.push(format!(
                "{cargo_rel}: declared [lib] path does not exist: {lib_path}"
            ));
        }
        let source_dir = parent_dir(&lib_path);
        if source_dir.is_empty() {
            let flat = scan_root_rust_dir(disk, dir, cargo, allow_subfolders, problems);
            if allow_subfolders && flat {
                problems.push(format!(
                    "remove {path_key} from allowRustSrcSubfolders; rust sources are already flat"
                ));
            }
        } else if let Some(flat) =
            scan_flat_rust_dir(disk, dir, source_dir, allow_subfolders, problems)
        {
            if allow_subfolders && flat {
                problems.push(format!(
                    "remove {path_key} from allowRustSrcSubfolders; {source_dir}/ is already flat"
                ));
            }
        }
        for bin_path in &bin_paths {
            if !disk.is_file(&dir.join(bin_path)) {
                problems.push(format!(
                    "{cargo_rel}: declared [[bin]] path does not exist: {bin_path}"
                ));
            }
        }
        return;
    }

    let has_lib_table = cargo.get("lib").is_some_and(Value::is_table);
    let custom_bin_only = !has_lib_table
        && !bin_tables.is_empty()
        && bin_tables.len() == bin_paths.len()
        && bin_paths
            .iter()
            .all(|p| p != "src" && !p.starts_with("src/"))
        && !disk.is_file(&dir.join("src/lib.rs"))
        && !disk.is_file(&dir.join("src/main.rs"))
        && !disk.exists(&dir.join("src/bin"));

    if custom_bin_only {
        let mut source_dirs: Vec<&str> = Vec::new();
        for bin_path in &bin_paths {
            if !disk.is_file(&dir.join(bin_path)) {
                problems.push(format!(
                    "{cargo_rel}: declared [[bin]] path does not exist: {bin_path}"
                ));
            }
            let parent = parent_dir(bin_path);
            if !source_dirs.contains(&parent) {
                source_dirs.push(parent);
            }
        }
        let mut any_checked = false;
        let mut all_flat = true;
        for source_dir in &source_dirs {
            if source_dir.is_empty() {
                any_checked = true;
                if !scan_root_rust_dir(disk, dir, cargo, allow_subfolders, problems) {
                    all_flat = false;
                }
            } else if let Some(flat) =
                scan_flat_rust_dir(disk, dir, source_dir, allow_subfolders, problems)
            {
                any_checked = true;
                if !flat {
                    all_flat = false;
                }
            }
        }
        if allow_subfolders && any_checked && all_flat {
            let label = if source_dirs.len() == 1 && !source_dirs[0].is_empty() {
                format!("{}/", source_dirs[0])
            } else {
                "rust sources".to_string()
            };
            let verb = if label == "rust sources" { "are" } else { "is" };
            problems.push(format!(
                "remove {path_key} from allowRustSrcSubfolders; {label} {verb} already flat"
            ));
        }
        return;
    }

    if let Some(flat) = scan_flat_rust_dir(disk, dir, "src", allow_subfolders, problems) {
        if allow_subfolders && flat {
            problems.push(format!(
                "remove {path_key} from allowRustSrcSubfolders; src/ is already flat"
            ));
        }
    }
    for bin_path in &bin_paths {
        if !disk.is_file(&dir.join(bin_path)) {
            problems.push(format!(
                "{cargo_rel}: declared [[bin]] path does not exist: {bin_path}"
            ));
        }
    }
}

fn check_rust_entry_path(
    root: &Root,
    dir: &Path,
    cargo: &Table,
    cargo_rel: &str,
    problems: &mut Vec<String>,
) {
    let disk = root.disk;
    let Some(raw_expected) = root.settings.rust_entry_path.as_deref() else {
        return;
    };
    let expected = normalize_manifest_path(raw_expected);
    if expected.is_empty() {
        return;
    }
    let has_lib_table = cargo.get("lib").is_some_and(Value::is_table);
    let bin_tables = declared_bin_tables(cargo);
    let has_lib_target = has_lib_table
        || bin_tables.is_empty()
        || disk.is_file(&dir.join("src/lib.rs"))
        || disk.is_file(&dir.join(&expected));
    if has_lib_target {
        let effective = declared_lib_path(cargo).unwrap_or_else(|| "src/lib.rs".to_string());
        if effective != expected {
            problems.push(format!("{cargo_rel}: [lib] path must be \"{expected}\""));
        }
    } else {
        let expected_dir = parent_dir(&expected);
        for bin in &bin_tables {
            let bin_path = bin
                .get("path")
                .and_then(Value::as_str)
                .map(normalize_manifest_path);
            if expected_dir.is_empty() {
                if bin_path
                    .as_deref()
                    .is_none_or(|p| !parent_dir(p).is_empty())
                {
                    problems.push(format!(
                        "{cargo_rel}: [[bin]] path must be at the package root (matching rustEntryPath \"{expected}\")"
                    ));
                }
            } else {
                let effective_dir = bin_path.as_deref().map(parent_dir).unwrap_or("src");
                if effective_dir != expected_dir {
                    problems.push(format!(
                        "{cargo_rel}: [[bin]] path must be under \"{expected_dir}/\" (matching rustEntryPath \"{expected}\")"
                    ));
                }
            }
        }
        if expected_dir.is_empty()
            && disk.exists(&dir.join("src"))
            && !problems
                .iter()
                .any(|p| p.contains("remove src/; Rust sources live at the package root"))
        {
            problems.push("remove src/; Rust sources live at the package root".to_string());
        }
    }
}

fn collect_dependency_tables<'a>(value: &'a Table, out: &mut Vec<&'a Value>) {
    for (key, nested) in value {
        if DEPENDENCY_TABLE_KEYS.contains(&key.as_str()) {
            out.push(nested);
        }
        if key == "target" || key.starts_with("target.") {
            if let Value::Table(t) = nested {
                collect_dependency_tables(t, out);
            }
        } else if let Value::Table(t) = nested {
            collect_dependency_tables(t, out);
        }
    }
}

/// Where a Rust package may keep its files.
fn layout_problems(
    root: &Root,
    dir: &Path,
    cargo: &Table,
    cargo_rel: &str,
    problems: &mut Vec<String>,
) {
    let disk = root.disk;
    let path_key = relative(&root.packages, dir);
    let allow_subfolders = root.settings.allow_rust_src_subfolders.contains(&path_key);
    scan_src_rust(
        disk,
        dir,
        cargo,
        cargo_rel,
        &path_key,
        allow_subfolders,
        problems,
    );
    check_rust_entry_path(root, dir, cargo, cargo_rel, problems);

    if disk.has(dir, "build.rs") && !disk.has_file(dir, "build.rs") {
        problems.push("build.rs must be a file beside Cargo.toml".to_string());
    }
    for name in FORBIDDEN_PACKAGE_DIRS {
        if disk.has(dir, name) {
            problems.push(format!(
                "remove forbidden Rust layout directory {name}/ from the package"
            ));
        }
    }
}

/// The layout checks of a package whose Cargo.toml flatcap generates. `crates.rs` checks the rest of its
/// `cargo` field.
fn generated_layout_problems(root: &Root, info: &PackageInfo, problems: &mut Vec<String>) {
    let mut cargo = Table::new();
    for key in ["bin", "test", "bench", "example"] {
        let targets = info.field("cargo").and_then(|cargo| cargo.get(key));
        let targets: Vec<Value> = targets
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|target| target.get("path")?.as_str())
            .map(|path| Value::Table(Table::from_iter([("path".to_string(), Value::from(path))])))
            .collect();
        if !targets.is_empty() {
            cargo.insert(key.to_string(), Value::Array(targets));
        }
    }
    let stated = info
        .field("cargo")
        .and_then(|cargo| cargo.get("lib")?.get("path")?.as_str());
    let entry = rust_entry(root, &info.dir).map(|file| relative(&info.dir, &file));
    if let Some(path) = stated.map(str::to_owned).or(entry) {
        let lib = Table::from_iter([("path".to_string(), Value::from(path))]);
        cargo.insert("lib".to_string(), Value::Table(lib));
    } else if !cargo.contains_key("bin") {
        let entry = root.settings.rust_entry_path.as_deref().unwrap_or("+.rs");
        problems.push(format!(
            "a Rust package needs a library at {entry} or a cargo.bin"
        ));
        return;
    }
    layout_problems(root, &info.dir, &cargo, "package.json", problems);
}

pub fn rust_package_problems(
    root: &Root,
    info: &PackageInfo,
    crates: &CrateIndex,
    catalog: &RootCatalog,
) -> Vec<String> {
    let disk = root.disk;
    let mut problems = Vec::new();
    let cargo_path = info.dir.join("Cargo.toml");
    if !disk.exists(&cargo_path) {
        if is_rust_package(root, info) {
            generated_layout_problems(root, info, &mut problems);
        }
        return problems;
    }
    let cargo_rel = root.relative(&cargo_path);
    let Some(cargo) = disk.cargo(&info.dir) else {
        problems.push(format!("{cargo_rel}: invalid Cargo.toml"));
        return problems;
    };
    let cargo = &cargo.table;
    let Some(package) = cargo.get("package").filter(|v| truthy_toml(v)) else {
        problems.push(format!(
            "{cargo_rel}: package Cargo.toml must declare [package]"
        ));
        return problems;
    };
    let package_table = package.as_table();
    let package_name = package_table
        .and_then(|t| t.get("name"))
        .and_then(Value::as_str);
    let expected_name = expected_crate_name(root, &info.dir);
    if package_name != Some(expected_name.as_str()) {
        problems.push(format!(
            "{cargo_rel}: [package] name must be {expected_name} (crateOwnerPrefix applies to the path)"
        ));
    }
    if let Some(lib) = cargo.get("lib").and_then(Value::as_table) {
        if let Some(lib_name) = lib.get("name") {
            let default = normalize_crate_lib_name(package_name.unwrap_or(&expected_name));
            if lib_name.as_str() != Some(default.as_str()) {
                problems.push(format!(
                    "{cargo_rel}: [lib] name must not differ from the default library name"
                ));
            }
        }
    }
    let lib_key = normalize_crate_lib_name(package_name.unwrap_or(&expected_name));
    if let Some(others) = crates.collisions.get(&lib_key) {
        if others.len() > 1 {
            for other in others {
                if other.info.dir == info.dir {
                    continue;
                }
                problems.push(format!(
                    "{cargo_rel}: crate library name collides with {}",
                    root.relative(&other.info.dir.join("Cargo.toml"))
                ));
            }
        }
    }

    layout_problems(root, &info.dir, cargo, &cargo_rel, &mut problems);

    let tests_dir = info.dir.join("__tests__");
    let declared = declared_test_bench_paths(cargo);
    if disk.exists(&tests_dir) {
        let undeclared: Vec<PathBuf> = disk
            .list(&tests_dir)
            .iter()
            .filter(|entry| entry.kind != Kind::Dir && entry.name.ends_with(".rs"))
            .filter(|entry| !declared.contains(&format!("__tests__/{}", entry.name)))
            .map(|entry| tests_dir.join(&*entry.name))
            .collect();
        for file in uncompiled(disk, cargo, &info.dir, undeclared) {
            let rel = relative(&info.dir, &file);
            problems.push(format!(
                "{cargo_rel}: nothing compiles {rel}; declare [[test]] or [[bench]] with path = \"{rel}\", or include it with `mod`"
            ));
        }
        for rel in &declared {
            if !rel.starts_with("__tests__/") {
                problems.push(format!(
                    "{cargo_rel}: Rust integration tests and benches must live under __tests__/ ({rel})"
                ));
                continue;
            }
            if !disk.is_file(&resolve(&info.dir, rel)) {
                problems.push(format!(
                    "{cargo_rel}: declared Rust path does not exist: {rel}"
                ));
            }
        }
    } else {
        for rel in &declared {
            if rel.starts_with("__tests__/") {
                problems.push(format!(
                    "{cargo_rel}: declared Rust path does not exist: {rel}"
                ));
            }
        }
    }

    let standalone = is_standalone_workspace_package(root, catalog, &info.dir, cargo);
    let mut tables = Vec::new();
    collect_dependency_tables(cargo, &mut tables);
    for table in tables {
        let Value::Table(table) = table else { continue };
        for (dep_name, spec) in table {
            let Value::Table(spec) = spec else { continue };
            if spec.get("path").is_some() {
                problems.push(format!("{cargo_rel}: dependency {dep_name} must use {dep_name}.workspace = true, not path"));
                continue;
            }
            if spec.get("workspace") != Some(&Value::Boolean(true)) {
                continue;
            }
            if standalone {
                let own = cargo
                    .get("workspace")
                    .and_then(Value::as_table)
                    .and_then(|w| w.get("dependencies"))
                    .and_then(Value::as_table);
                if !own.is_some_and(|t| t.contains_key(dep_name)) {
                    problems.push(format!(
                        "{cargo_rel}: workspace dependency {dep_name} is missing from this standalone workspace's own [workspace.dependencies]"
                    ));
                }
                continue;
            }
            if !catalog.keys.contains(dep_name) {
                problems.push(format!(
                    "{cargo_rel}: workspace dependency {dep_name} is missing from root [workspace.dependencies]"
                ));
                continue;
            }
            let Some(RootEntry::WorkspaceCrate(entry)) = catalog.entries.get(dep_name) else {
                continue;
            };
            if let Some(violation) = crate_restriction(root, &info.dir, &entry.crate_name, crates) {
                problems.push(format!("{cargo_rel}: {violation}"));
            }
            if !crates
                .index
                .contains_key(&normalize_crate_lib_name(&entry.crate_name))
            {
                problems.push(format!(
                    "{cargo_rel}: workspace dependency {dep_name} is not a workspace crate"
                ));
            }
        }
    }
    problems
}

/// JavaScript truthiness of a TOML value (`cargo.package` is tested with `!cargo.package`).
fn truthy_toml(value: &Value) -> bool {
    match value {
        Value::String(s) => !s.is_empty(),
        Value::Integer(i) => *i != 0,
        Value::Float(f) => *f != 0.0 && !f.is_nan(),
        Value::Boolean(b) => *b,
        _ => true,
    }
}

/// Whether `dir` is the crate that all packages are, or the one through which apps use it.
fn is_shared_crate(root: &Root, dir: &Path) -> bool {
    root.settings.shared_crate.is_some()
        && (dir == root.packages
            || dir == root.packages.join(APPS)
            || dir.parent() == Some(&root.packages.join(PARTS)))
}

/// Cargo packages under packagesDir with no package.json beside them.
fn stray_cargo_packages(root: &Root) -> Vec<String> {
    fn visit(root: &Root, dir: &Path, problems: &mut Vec<String>) {
        let listing = root.disk.list(dir);
        for entry in listing.dirs() {
            if !entry.ignored && !is_skipped_dir_name(&entry.name) {
                visit(root, &dir.join(&*entry.name), problems);
            }
        }
        if listing.get("Cargo.toml").is_some()
            && !is_shared_crate(root, dir)
            && !root.disk.has(dir, "package.json")
            && root
                .disk
                .cargo(dir)
                .is_some_and(|cargo| cargo.table.get("package").is_some_and(truthy_toml))
        {
            problems.push(format!(
                "{}: Cargo.toml with [package] must sit beside package.json",
                root.relative(&dir.join("Cargo.toml"))
            ));
        }
    }
    let mut problems = Vec::new();
    visit(root, &root.packages, &mut problems);
    problems
}

fn rust_workspace_problems(
    root: &Root,
    rust_packages: &[Arc<PackageInfo>],
    catalog: &RootCatalog,
) -> Vec<String> {
    let mut problems = Vec::new();
    if rust_packages.is_empty() {
        return problems;
    }
    let root_cargo = root.disk.cargo(&root.dir);
    let workspace = root_cargo
        .as_ref()
        .and_then(|c| c.table.get("workspace"))
        .filter(|v| truthy_toml(v));
    let Some(workspace) = workspace else {
        problems.push("Cargo.toml: add [workspace] listing every Rust package".to_string());
        return problems;
    };
    let members: HashSet<String> =
        workspace_path_list(workspace.as_table().and_then(|w| w.get("members")))
            .iter()
            .map(|m| m.replace('\\', "/"))
            .collect();
    let entries: HashSet<&str> = catalog
        .workspace_crates
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    for info in rust_packages {
        let member = root.relative(&info.dir);
        let has_workspace = root
            .disk
            .cargo(&info.dir)
            .is_some_and(|c| c.table.get("workspace").is_some_and(Value::is_table));
        let excluded = catalog.excludes.contains(&member);
        if has_workspace && excluded {
            continue;
        }
        if has_workspace {
            problems.push(format!(
                "Cargo.toml: {member}/Cargo.toml defines [workspace]; add \"{member}\" to root [workspace].exclude to keep it a standalone workspace, or remove its [workspace] table and list it in [workspace].members"
            ));
            continue;
        }
        if excluded {
            problems.push(format!(
                "Cargo.toml: [workspace].exclude lists {member} but {member}/Cargo.toml has no [workspace]; add a [workspace] table to make it a standalone workspace, or remove it from exclude and list it in [workspace].members"
            ));
            continue;
        }
        if !members.contains(&member) {
            problems.push(format!(
                "Cargo.toml: [workspace].members must include {member}"
            ));
        }
        if !entries.contains(member.as_str()) {
            problems.push(format!(
                "Cargo.toml: [workspace.dependencies] must include path = \"{member}\" for the Rust package"
            ));
        }
    }
    for entry in &catalog.workspace_crates {
        if is_shared_crate(root, &entry.package_dir) {
            continue;
        }
        if !is_rust_flatcap_package(root.disk, &entry.package_dir) {
            problems.push(format!(
                "Cargo.toml: [workspace.dependencies].{} must point at a Rust Flatcap package ({})",
                entry.key, entry.path
            ));
        }
        let name_ok = entry.key == entry.expected_name
            || entry.package_rename.as_deref() == Some(entry.expected_name.as_str());
        if !name_ok {
            problems.push(format!(
                "Cargo.toml: [workspace.dependencies].{} crate name must be {}",
                entry.key, entry.expected_name
            ));
        }
    }
    problems
}

/// The whole-workspace facts that package checks compare against.
pub struct Scan {
    pub packages: Vec<Arc<PackageInfo>>,
    pub root_catalog: RootCatalog,
    pub crate_catalog: CrateIndex,
    /// What is wrong with the workspace's Cargo.toml and its Cargo packages as a whole.
    pub problems: Vec<String>,
}

/// Whether packages are looked for in a directory of this name: not in build output, `generated/`, asset
/// trees or a package's `+/` exports.
fn holds_packages(name: &str) -> bool {
    !matches!(
        name,
        "node_modules" | "dist" | "build" | "coverage" | "+" | "generated"
    ) && !name.starts_with(['.', '@'])
}

/// The packages in `dir` and below it, for a `dir` in packagesDir. Symlinks and ignored directories are
/// not entered.
pub fn packages_below(root: &Root, dir: &Path) -> Vec<Arc<PackageInfo>> {
    fn visit(disk: &Disk, dir: &Path, result: &mut Vec<Arc<PackageInfo>>) {
        let listing = disk.list(dir);
        if listing.get("package.json").is_some() {
            result.push(disk.package(dir));
        }
        for entry in listing.dirs() {
            if !entry.ignored && holds_packages(&entry.name) {
                visit(disk, &dir.join(&*entry.name), result);
            }
        }
    }
    let mut result = Vec::new();
    if inside(&root.packages, dir) && segments(&relative(&root.packages, dir)).all(holds_packages) {
        visit(root.disk, dir, &mut result);
    }
    result
}

/// Collects the facts of a workspace whose packagesDir has been walked.
pub fn collect_scan(root: &Root) -> Scan {
    let (packages, root_catalog) = rayon::join(
        || packages_below(root, &root.packages),
        || build_root_workspace_catalog(root),
    );
    let of_workspace = || {
        let rust_packages: Vec<Arc<PackageInfo>> = packages
            .iter()
            .filter(|p| has_package_cargo(root.disk, &p.dir))
            .cloned()
            .collect();
        rust_workspace_problems(root, &rust_packages, &root_catalog)
    };
    let (crate_catalog, (mut problems, stray)) = rayon::join(
        || build_crate_index(root, &packages, &root_catalog),
        || rayon::join(of_workspace, || stray_cargo_packages(root)),
    );
    problems.extend(stray);
    Scan {
        packages,
        root_catalog,
        crate_catalog,
        problems,
    }
}
