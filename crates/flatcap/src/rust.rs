//! Rust package rules, and the workspace scan that `package-manifest` shares between files.

use crate::paths::*;
use crate::settings::Settings;
use crate::workspace::{relative_path, Env, PackageInfo};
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

pub fn read_cargo(file: &Path) -> Option<Table> {
    let text = std::fs::read_to_string(file).ok()?;
    text.parse::<Table>().ok()
}

fn is_skipped_dir_name(name: &str) -> bool {
    SKIP_WALK_DIRS.contains(&name) || (name.starts_with('.') && name != ".")
}

pub fn has_package_cargo(dir: &Path) -> bool {
    is_file(&dir.join("Cargo.toml"))
}

/// The entry file of a Rust package's library where flatcap generates the manifests.
pub fn rust_entry(settings: &Settings, dir: &Path) -> Option<PathBuf> {
    let entry = normalize_manifest_path(settings.rust_entry_path.as_deref().unwrap_or("+.rs"));
    Some(dir.join(entry)).filter(|file| is_file(file))
}

/// Whether a package holds Rust code. With `cratesDir` set it says so in package.json, or by its entry
/// file, and otherwise by its Cargo.toml.
pub fn is_rust_package(settings: &Settings, info: &PackageInfo) -> bool {
    has_package_cargo(&info.dir)
        || (settings.crates_dir.is_some()
            && (info.field("cargo").is_some() || rust_entry(settings, &info.dir).is_some()))
}

pub fn package_path_key(env: &Env, dir: &Path) -> String {
    segments(&relative_path(&env.packages, dir)).join("/")
}

pub fn crate_name_separator(env: &Env) -> &'static str {
    if env.settings.crate_name_separator.as_deref() == Some("_") {
        "_"
    } else {
        "-"
    }
}

pub fn expected_crate_name(env: &Env, dir: &Path) -> String {
    let prefix = env
        .settings
        .crate_owner_prefix
        .clone()
        .unwrap_or_default()
        .replace('\\', "/");
    let prefix = prefix.strip_suffix('/').unwrap_or(&prefix).to_string();
    let mut parts: Vec<String> = segments(&relative_path(&env.packages, dir))
        .into_iter()
        .map(|s| s.strip_prefix(['+', '@']).map(str::to_owned).unwrap_or(s))
        .collect();
    if !prefix.is_empty() {
        let prefix_parts: Vec<&str> = prefix.split('/').filter(|s| !s.is_empty()).collect();
        let head: Vec<&str> = parts
            .iter()
            .take(prefix_parts.len())
            .map(String::as_str)
            .collect();
        if head.join("/") == prefix_parts.join("/") {
            parts = parts.split_off(prefix_parts.len().min(parts.len()));
        }
    }
    parts.join(crate_name_separator(env))
}

fn relative_from_root(env: &Env, target: &Path) -> String {
    relative_path(&env.root, target).replace('\\', "/")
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
}

fn classify_workspace_dependency(env: &Env, key: &str, spec: &Value) -> RootEntry {
    let Value::Table(spec) = spec else {
        return RootEntry::Catalog;
    };
    let Some(Value::String(path)) = spec.get("path") else {
        return RootEntry::Catalog;
    };
    let package_dir = resolve(&env.root, path);
    let rel = relative_from_root(env, &package_dir);
    if !inside(&env.packages, &package_dir) {
        return RootEntry::ExternalPath;
    }
    let expected_name = expected_crate_name(env, &package_dir);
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

pub fn build_root_workspace_catalog(env: &Env) -> RootCatalog {
    let root_cargo = read_cargo(&env.root.join("Cargo.toml"));
    let table = root_cargo
        .as_ref()
        .and_then(|c| c.get("workspace"))
        .and_then(Value::as_table)
        .and_then(|w| w.get("dependencies"))
        .and_then(Value::as_table);
    let mut catalog = RootCatalog::default();
    if let Some(table) = table {
        for (key, spec) in table {
            catalog.keys.insert(key.clone());
            let entry = classify_workspace_dependency(env, key, spec);
            if let RootEntry::WorkspaceCrate(c) = &entry {
                catalog.workspace_crates.push(c.clone());
            }
            catalog.entries.insert(key.clone(), entry);
        }
    }
    catalog
}

fn is_rust_flatcap_package(dir: &Path) -> bool {
    exists(&dir.join("Cargo.toml")) && exists(&dir.join("package.json"))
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

fn root_workspace_excludes(env: &Env) -> HashSet<String> {
    let cargo = read_cargo(&env.root.join("Cargo.toml"));
    let exclude = cargo
        .as_ref()
        .and_then(|c| c.get("workspace"))
        .and_then(Value::as_table)
        .and_then(|w| w.get("exclude"));
    workspace_path_list(exclude)
        .iter()
        .map(|s| normalize_manifest_path(s))
        .collect()
}

fn is_standalone_workspace_package(env: &Env, dir: &Path, cargo: &Table) -> bool {
    let member = relative_from_root(env, dir);
    cargo.get("workspace").is_some_and(Value::is_table)
        && root_workspace_excludes(env).contains(&member)
}

fn workspace_entry_for_member<'a>(
    catalog: &'a RootCatalog,
    member: &str,
) -> Option<&'a WorkspaceCrate> {
    catalog.workspace_crates.iter().find(|e| e.path == member)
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

pub fn build_crate_index(env: &Env, packages: &[Arc<PackageInfo>]) -> CrateIndex {
    let mut out = CrateIndex::default();
    for info in packages {
        let cargo_path = info.dir.join("Cargo.toml");
        if !exists(&cargo_path) {
            continue;
        }
        let Some(cargo) = read_cargo(&cargo_path) else {
            continue;
        };
        let Some(package) = cargo.get("package").and_then(Value::as_table) else {
            continue;
        };
        let name = package
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| expected_crate_name(env, &info.dir));
        let lib = normalize_crate_lib_name(&name);
        let entry = CrateEntry {
            info: info.clone(),
            crate_name: name,
        };
        out.index.insert(lib.clone(), entry.clone());
        out.collisions.entry(lib).or_default().push(entry);
    }
    out
}

fn crate_restriction(
    env: &Env,
    importer_dir: &Path,
    crate_name: &str,
    crates: &CrateIndex,
) -> Option<String> {
    let lib = normalize_crate_lib_name(crate_name);
    let target = crates.index.get(&lib)?;
    let parent = protected_parent(env, &env.info(importer_dir), &target.info)?;
    Some(format!(
        "rust dependency {crate_name} is protected to {parent} and its descendants"
    ))
}

/// The package that a `_` folder protects `target` to, when `importer` is not inside it.
pub fn protected_parent(env: &Env, importer: &PackageInfo, target: &PackageInfo) -> Option<String> {
    let target_name = target.name.as_deref()?;
    let scope = env.scope.clone();
    let after = &target_name[target_name.find('/').map(|i| i + 1).unwrap_or(0)..];
    let parts: Vec<&str> = after.split('.').collect();
    for index in 0..parts.len() {
        if !parts[index].starts_with('_') {
            continue;
        }
        let parent = format!("{scope}/{}", parts[..index].join("."));
        let allowed = importer
            .name
            .as_deref()
            .is_some_and(|n| n == parent || n.starts_with(&format!("{parent}.")));
        let detached = inside(&env.packages, &importer.dir)
            && segments(&relative_path(&env.packages, &importer.dir))
                .iter()
                .any(|s| s.starts_with('+'));
        if detached || !allowed {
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

fn dir_contains_rs_files(dir: &Path) -> bool {
    for (name, file_type) in read_dir_sorted(dir) {
        if file_type.is_dir() {
            if is_root_rust_skipped_dir(&name) {
                continue;
            }
            let child = dir.join(&name);
            if exists(&child.join("package.json")) || exists(&child.join("Cargo.toml")) {
                continue;
            }
            if dir_contains_rs_files(&child) {
                return true;
            }
        } else if name.ends_with(".rs") {
            return true;
        }
    }
    false
}

fn scan_flat_rust_dir(
    dir: &Path,
    source_dir: &str,
    allow_subfolders: bool,
    problems: &mut Vec<String>,
) -> Option<bool> {
    let target_dir = dir.join(source_dir);
    if !exists(&target_dir) {
        problems.push(format!(
            "rust package must have a flat {source_dir}/ directory"
        ));
        return None;
    }
    let mut flat = true;
    for (name, file_type) in read_dir_sorted(&target_dir) {
        if file_type.is_dir() {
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
    dir: &Path,
    cargo: &Table,
    allow_subfolders: bool,
    problems: &mut Vec<String>,
) -> bool {
    if exists(&dir.join("src")) && !has_declared_target_under_src(cargo) {
        problems.push("remove src/; Rust sources live at the package root".to_string());
    }
    let mut flat = true;
    for (name, file_type) in read_dir_sorted(dir) {
        if !file_type.is_dir() || name == "src" || is_root_rust_skipped_dir(&name) {
            continue;
        }
        let child = dir.join(&name);
        if exists(&child.join("package.json")) || exists(&child.join("Cargo.toml")) {
            continue;
        }
        if dir_contains_rs_files(&child) {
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
        if !is_file(&dir.join(&lib_path)) {
            problems.push(format!(
                "{cargo_rel}: declared [lib] path does not exist: {lib_path}"
            ));
        }
        let source_dir = parent_dir(&lib_path);
        if source_dir.is_empty() {
            let flat = scan_root_rust_dir(dir, cargo, allow_subfolders, problems);
            if allow_subfolders && flat {
                problems.push(format!(
                    "remove {path_key} from allowRustSrcSubfolders; rust sources are already flat"
                ));
            }
        } else if let Some(flat) = scan_flat_rust_dir(dir, source_dir, allow_subfolders, problems) {
            if allow_subfolders && flat {
                problems.push(format!(
                    "remove {path_key} from allowRustSrcSubfolders; {source_dir}/ is already flat"
                ));
            }
        }
        for bin_path in &bin_paths {
            if !is_file(&dir.join(bin_path)) {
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
        && !is_file(&dir.join("src/lib.rs"))
        && !is_file(&dir.join("src/main.rs"))
        && !exists(&dir.join("src/bin"));

    if custom_bin_only {
        let mut source_dirs: Vec<&str> = Vec::new();
        for bin_path in &bin_paths {
            if !is_file(&dir.join(bin_path)) {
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
                if !scan_root_rust_dir(dir, cargo, allow_subfolders, problems) {
                    all_flat = false;
                }
            } else if let Some(flat) =
                scan_flat_rust_dir(dir, source_dir, allow_subfolders, problems)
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

    if let Some(flat) = scan_flat_rust_dir(dir, "src", allow_subfolders, problems) {
        if allow_subfolders && flat {
            problems.push(format!(
                "remove {path_key} from allowRustSrcSubfolders; src/ is already flat"
            ));
        }
    }
    for bin_path in &bin_paths {
        if !is_file(&dir.join(bin_path)) {
            problems.push(format!(
                "{cargo_rel}: declared [[bin]] path does not exist: {bin_path}"
            ));
        }
    }
}

fn check_rust_entry_path(
    env: &Env,
    dir: &Path,
    cargo: &Table,
    cargo_rel: &str,
    problems: &mut Vec<String>,
) {
    let Some(raw_expected) = env.settings.rust_entry_path.as_deref() else {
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
        || is_file(&dir.join("src/lib.rs"))
        || is_file(&dir.join(&expected));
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
            && exists(&dir.join("src"))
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
    env: &Env,
    dir: &Path,
    cargo: &Table,
    cargo_rel: &str,
    problems: &mut Vec<String>,
) {
    let path_key = package_path_key(env, dir);
    let allow_subfolders = env.settings.allow_rust_src_subfolders.contains(&path_key);
    scan_src_rust(dir, cargo, cargo_rel, &path_key, allow_subfolders, problems);
    check_rust_entry_path(env, dir, cargo, cargo_rel, problems);

    let build_rs = dir.join("build.rs");
    if exists(&build_rs) && !is_file(&build_rs) {
        problems.push("build.rs must be a file beside Cargo.toml".to_string());
    }
    for name in FORBIDDEN_PACKAGE_DIRS {
        if exists(&dir.join(name)) {
            problems.push(format!(
                "remove forbidden Rust layout directory {name}/ from the package"
            ));
        }
    }
}

/// The layout checks of a package whose Cargo.toml flatcap generates. `crates.rs` checks the rest of its
/// `cargo` field.
fn generated_layout_problems(env: &Env, info: &PackageInfo, problems: &mut Vec<String>) {
    let mut cargo = Table::new();
    let target_paths = |key: &str| -> Vec<Value> {
        let targets = info.field("cargo").and_then(|cargo| cargo.get(key));
        let targets = match targets {
            Some(serde_json::Value::Array(items)) => items.as_slice(),
            _ => &[],
        };
        targets
            .iter()
            .filter_map(|target| target.get("path")?.as_str())
            .map(|path| Value::Table(Table::from_iter([("path".to_string(), Value::from(path))])))
            .collect()
    };
    for key in ["bin", "test", "bench", "example"] {
        let targets = target_paths(key);
        if !targets.is_empty() {
            cargo.insert(key.to_string(), Value::Array(targets));
        }
    }
    let stated = info
        .field("cargo")
        .and_then(|cargo| cargo.get("lib")?.get("path")?.as_str());
    let entry = rust_entry(env.settings, &info.dir).map(|file| relative_path(&info.dir, &file));
    if let Some(path) = stated.map(str::to_owned).or(entry) {
        let lib = Table::from_iter([("path".to_string(), Value::from(path))]);
        cargo.insert("lib".to_string(), Value::Table(lib));
    } else if !cargo.contains_key("bin") {
        let entry = env.settings.rust_entry_path.as_deref().unwrap_or("+.rs");
        problems.push(format!(
            "a Rust package needs a library at {entry} or a cargo.bin"
        ));
        return;
    }
    layout_problems(env, &info.dir, &cargo, "package.json", problems);
}

pub fn rust_package_problems(
    env: &Env,
    info: &PackageInfo,
    crates: &CrateIndex,
    root: &RootCatalog,
) -> Vec<String> {
    let mut problems = Vec::new();
    let cargo_path = info.dir.join("Cargo.toml");
    if !exists(&cargo_path) {
        if is_rust_package(env.settings, info) {
            generated_layout_problems(env, info, &mut problems);
        }
        return problems;
    }
    let cargo_rel = relative_path(&env.root, &cargo_path).replace('\\', "/");
    let Some(cargo) = read_cargo(&cargo_path) else {
        problems.push(format!("{cargo_rel}: invalid Cargo.toml"));
        return problems;
    };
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
    let expected_name = expected_crate_name(env, &info.dir);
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
                    relative_path(&env.root, &other.info.dir.join("Cargo.toml")).replace('\\', "/")
                ));
            }
        }
    }

    layout_problems(env, &info.dir, &cargo, &cargo_rel, &mut problems);

    let tests_dir = info.dir.join("__tests__");
    let declared = declared_test_bench_paths(&cargo);
    if exists(&tests_dir) {
        for (name, file_type) in read_dir_sorted(&tests_dir) {
            if file_type.is_dir() || !name.ends_with(".rs") {
                continue;
            }
            let rel = format!("__tests__/{name}");
            if !declared.contains(&rel) {
                problems.push(format!(
                    "{cargo_rel}: declare [[test]] or [[bench]] with path = \"{rel}\""
                ));
            }
        }
        for rel in &declared {
            if !rel.starts_with("__tests__/") {
                problems.push(format!(
                    "{cargo_rel}: Rust integration tests and benches must live under __tests__/ ({rel})"
                ));
                continue;
            }
            if !is_file(&info.dir.join(rel)) {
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

    let standalone = is_standalone_workspace_package(env, &info.dir, &cargo);
    let mut tables = Vec::new();
    collect_dependency_tables(&cargo, &mut tables);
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
            if !root.keys.contains(dep_name) {
                problems.push(format!(
                    "{cargo_rel}: workspace dependency {dep_name} is missing from root [workspace.dependencies]"
                ));
                continue;
            }
            let Some(RootEntry::WorkspaceCrate(entry)) = root.entries.get(dep_name) else {
                continue;
            };
            if let Some(violation) = crate_restriction(env, &info.dir, &entry.crate_name, crates) {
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

pub fn walk_stray_package_cargo(env: &Env) -> Vec<String> {
    let mut problems = Vec::new();
    fn visit(env: &Env, dir: &Path, problems: &mut Vec<String>) {
        for (name, file_type) in read_dir_sorted(dir) {
            if !file_type.is_dir() || is_skipped_dir_name(&name) {
                continue;
            }
            visit(env, &dir.join(name), problems);
        }
        let cargo_path = dir.join("Cargo.toml");
        if !exists(&cargo_path) {
            return;
        }
        let Some(cargo) = read_cargo(&cargo_path) else {
            return;
        };
        if !cargo.get("package").is_some_and(truthy_toml) {
            return;
        }
        if !exists(&dir.join("package.json")) {
            problems.push(format!(
                "{}: Cargo.toml with [package] must sit beside package.json",
                relative_path(&env.root, &cargo_path).replace('\\', "/")
            ));
        }
    }
    visit(env, &env.packages, &mut problems);
    problems
}

pub fn rust_workspace_problems(
    env: &Env,
    rust_packages: &[Arc<PackageInfo>],
    root: &RootCatalog,
) -> Vec<String> {
    let mut problems = Vec::new();
    if rust_packages.is_empty() {
        return problems;
    }
    let root_cargo = read_cargo(&env.root.join("Cargo.toml"));
    let workspace = root_cargo
        .as_ref()
        .and_then(|c| c.get("workspace"))
        .filter(|v| truthy_toml(v));
    let Some(workspace) = workspace else {
        problems.push("Cargo.toml: add [workspace] listing every Rust package".to_string());
        return problems;
    };
    let members: HashSet<String> = match workspace.as_table().and_then(|w| w.get("members")) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str())
            .map(|m| m.replace('\\', "/"))
            .collect(),
        Some(Value::String(s)) => [s.replace('\\', "/")].into_iter().collect(),
        _ => HashSet::new(),
    };
    let excludes = root_workspace_excludes(env);
    for info in rust_packages {
        let member = relative_from_root(env, &info.dir);
        let own_cargo = read_cargo(&info.dir.join("Cargo.toml"));
        let has_workspace = own_cargo
            .as_ref()
            .is_some_and(|c| c.get("workspace").is_some_and(Value::is_table));
        let excluded = excludes.contains(&member);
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
        if workspace_entry_for_member(root, &member).is_none() {
            problems.push(format!(
                "Cargo.toml: [workspace.dependencies] must include path = \"{member}\" for the Rust package"
            ));
        }
    }
    for entry in &root.workspace_crates {
        if !is_rust_flatcap_package(&entry.package_dir) {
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

/// The whole-workspace facts a package check compares against, collected once per run and root.
pub struct Scan {
    pub packages: Vec<Arc<PackageInfo>>,
    pub root_catalog: RootCatalog,
    pub crate_catalog: CrateIndex,
    pub workspace_problems: Vec<String>,
    pub stray_problems: Vec<String>,
}

pub fn all_packages(env: &Env) -> Vec<Arc<PackageInfo>> {
    let mut result = Vec::new();
    fn visit(env: &Env, dir: &Path, result: &mut Vec<Arc<PackageInfo>>) {
        if exists(&dir.join("package.json")) {
            result.push(env.info(dir));
        }
        for (name, file_type) in read_dir_sorted(dir) {
            // Do not traverse symlinks, generated output, fixtures, or package asset trees.
            if file_type.is_dir()
                && ![
                    "node_modules",
                    "dist",
                    "build",
                    "coverage",
                    "+",
                    "generated",
                ]
                .contains(&name.as_str())
                && !name.starts_with(['.', '@'])
            {
                visit(env, &dir.join(name), result);
            }
        }
    }
    visit(env, &env.packages, &mut result);
    result
}

pub fn collect_scan(env: &Env) -> Scan {
    let packages = all_packages(env);
    let root_catalog = build_root_workspace_catalog(env);
    let crate_catalog = build_crate_index(env, &packages);
    let rust_packages: Vec<Arc<PackageInfo>> = packages
        .iter()
        .filter(|p| has_package_cargo(&p.dir))
        .cloned()
        .collect();
    Scan {
        workspace_problems: rust_workspace_problems(env, &rust_packages, &root_catalog),
        stray_problems: walk_stray_package_cargo(env),
        packages,
        root_catalog,
        crate_catalog,
    }
}
