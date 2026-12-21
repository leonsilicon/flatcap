//! A checked file's environment: where the workspace root is, which package owns a file and
//! what that says about the file.

use crate::json::{self, is_object, truthy};
use crate::paths::*;
use crate::rules::Diagnostic;
use crate::rust::Scan;
use crate::settings::Settings;
use dashmap::DashMap;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

pub const CODE_EXTENSIONS: [&str; 8] = ["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx"];

/// `codeExtension`: /\.(?:[cm]?[jt]s|[jt]sx)$/ on a file name or target.
pub fn has_code_extension(name: &str) -> bool {
    strip_code_extension(name).is_some()
}

/// `name.replace(codeExtension, "")` when it matches.
pub fn strip_code_extension(name: &str) -> Option<&str> {
    for ext in [".js", ".jsx", ".ts", ".tsx", ".mjs", ".cjs", ".mts", ".cts"] {
        if let Some(stem) = name.strip_suffix(ext) {
            return Some(stem);
        }
    }
    None
}

#[derive(Debug)]
pub struct PackageInfo {
    pub dir: PathBuf,
    pub manifest: Option<Value>,
    pub name: Option<String>,
}

impl PackageInfo {
    pub fn field(&self, key: &str) -> Option<&Value> {
        self.manifest.as_ref().and_then(|m| m.get(key))
    }
}

pub fn read_manifest(dir: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(dir.join("package.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    is_object(Some(&value)).then_some(value)
}

/// State shared by every file of one run.
pub struct Context {
    pub settings: Settings,
    pub cwd: PathBuf,
    infos: DashMap<PathBuf, Arc<PackageInfo>>,
    roots: DashMap<PathBuf, PathBuf>,
    pub scans: DashMap<PathBuf, Arc<OnceLock<Scan>>>,
    pub package_problems: DashMap<PathBuf, Arc<OnceLock<Vec<String>>>>,
    pub graph_findings: DashMap<PathBuf, Arc<OnceLock<Vec<Diagnostic>>>>,
}

impl Context {
    pub fn new(settings: Settings, cwd: PathBuf) -> Self {
        Context {
            settings,
            cwd,
            infos: DashMap::new(),
            roots: DashMap::new(),
            scans: DashMap::new(),
            package_problems: DashMap::new(),
            graph_findings: DashMap::new(),
        }
    }

    pub fn info(&self, dir: &Path) -> Arc<PackageInfo> {
        if let Some(found) = self.infos.get(dir) {
            return found.clone();
        }
        let manifest = read_manifest(dir);
        let name = manifest
            .as_ref()
            .and_then(|m| m.get("name"))
            .and_then(|n| match n {
                Value::Null => None,
                Value::String(s) => Some(s.clone()),
                other => Some(other.to_string()),
            });
        let info = Arc::new(PackageInfo {
            dir: dir.to_path_buf(),
            manifest,
            name,
        });
        self.infos.entry(dir.to_path_buf()).or_insert(info).clone()
    }

    /// Starting at the file also supports editor integrations and per-file config lookup.
    fn find_root(&self, filename: &Path) -> PathBuf {
        let start = filename.parent().unwrap_or(Path::new("/")).to_path_buf();
        if let Some(found) = self.roots.get(&start) {
            return found.clone();
        }
        let mut dir = start.clone();
        let mut fallback: Option<PathBuf> = None;
        let root = loop {
            let manifest = read_manifest(&dir);
            if truthy(manifest.as_ref().and_then(|m| m.get("workspaces"))) {
                break dir;
            }
            if exists(&dir.join("packages")) && fallback.is_none() {
                fallback = Some(dir.clone());
            }
            match dir.parent() {
                Some(parent) if parent != dir => dir = parent.to_path_buf(),
                _ => break fallback.unwrap_or_else(|| self.cwd.clone()),
            }
        };
        self.roots.insert(start, root.clone());
        root
    }
}

pub struct Env<'a> {
    pub ctx: &'a Context,
    pub settings: &'a Settings,
    pub text: &'a str,
    pub filename: PathBuf,
    pub root: PathBuf,
    pub packages: PathBuf,
    pub scope: String,
    pub owner: Option<Arc<PackageInfo>>,
    pub managed: bool,
    pub relative: String,
    pub folders: Vec<String>,
    pub ignored: bool,
    pub test: bool,
    pub src: bool,
    pub wrapper: bool,
    pub detached: bool,
}

impl<'a> Env<'a> {
    pub fn new(ctx: &'a Context, filename: &Path, text: &'a str) -> Env<'a> {
        let settings = &ctx.settings;
        let root = match &settings.root_dir {
            Some(dir) => resolve(&ctx.cwd, dir),
            None => ctx.find_root(filename),
        };
        let packages = resolve(
            &root,
            settings.packages_dir.as_deref().unwrap_or("packages"),
        );
        let scope = settings.scope.as_deref().unwrap_or("@-");
        let scope = scope.strip_suffix('/').unwrap_or(scope).to_string();
        let mut owner = None;
        let mut dir = filename.parent().map(Path::to_path_buf).unwrap_or_default();
        while inside(&root, &dir) {
            if exists(&dir.join("package.json")) {
                owner = Some(ctx.info(&dir));
                break;
            }
            if dir == root {
                break;
            }
            match dir.parent() {
                Some(parent) if parent != dir => dir = parent.to_path_buf(),
                _ => break,
            }
        }
        let managed = owner.as_ref().is_some_and(|o| inside(&packages, &o.dir));
        let relative = owner
            .as_ref()
            .map(|o| relative_path(&o.dir, filename))
            .unwrap_or_default();
        let folders = segments(&dirname_str(&relative));
        let ignored = folders
            .iter()
            .any(|s| s.starts_with('@') || (s.starts_with('.') && s != ".") || s == "generated");
        let owner_segments = owner
            .as_ref()
            .map(|o| segments(&relative_path(&packages, &o.dir)));
        let test = folders.iter().any(|s| s == "__tests__")
            || owner_segments
                .as_ref()
                .is_some_and(|s| s.iter().any(|s| s == "__tests__"));
        let owner_has_cargo = owner
            .as_ref()
            .is_some_and(|o| exists(&o.dir.join("Cargo.toml")));
        let src = settings.allow_source_directory == Some(true)
            && folders.first().map(String::as_str) == Some("src")
            && !owner_has_cargo;
        let wrapper = owner.as_ref().is_some_and(|o| {
            inside(
                &resolve(
                    &packages,
                    settings.wrappers_dir.as_deref().unwrap_or("com/npmjs"),
                ),
                &o.dir,
            )
        });
        let detached = managed
            && owner_segments
                .as_ref()
                .is_some_and(|s| s.iter().any(|s| s.starts_with('+')));
        Env {
            ctx,
            settings,
            text,
            filename: filename.to_path_buf(),
            root,
            packages,
            scope,
            owner,
            managed,
            relative,
            folders,
            ignored,
            test,
            src,
            wrapper,
            detached,
        }
    }

    pub fn active(&self) -> bool {
        self.managed && !self.ignored
    }

    pub fn info(&self, dir: &Path) -> Arc<PackageInfo> {
        self.ctx.info(dir)
    }

    pub fn expected_name(&self, dir: &Path) -> String {
        let parts: Vec<String> = segments(&relative_path(&self.packages, dir))
            .into_iter()
            .map(|s| s.strip_prefix(['+', '@']).map(str::to_owned).unwrap_or(s))
            .collect();
        format!("{}/{}", self.scope, parts.join("."))
    }

    pub fn resolve_package(&self, name: &str) -> Option<Arc<PackageInfo>> {
        let rest = name.strip_prefix(&format!("{}/", self.scope))?;
        let parts: Vec<&str> = rest.split('.').collect();
        // Never let malformed names or subpaths escape packagesDir.
        if parts
            .iter()
            .any(|s| s.is_empty() || s.contains(['/', '\\']) || *s == "..")
        {
            return None;
        }
        let mut candidates = vec![self.packages.clone()];
        for part in parts {
            candidates = candidates
                .iter()
                .flat_map(|dir| {
                    [part.to_string(), format!("+{part}"), format!("@{part}")]
                        .into_iter()
                        .map(|s| dir.join(s))
                        .collect::<Vec<_>>()
                })
                .filter(|dir| is_dir(dir))
                .collect();
        }
        candidates
            .iter()
            .map(|dir| self.info(dir))
            .find(|p| p.name.as_deref() == Some(name))
    }

    pub fn relative_to_root(&self, target: &Path) -> String {
        relative_path(&self.root, target).replace('\\', "/")
    }
}

/// `path.relative(from, to)` for paths that may not be normalized yet.
pub fn relative_path(from: &Path, to: &Path) -> String {
    relative(&normalize(from), &normalize(to))
}

/// `localTarget(dir, target)`: the file of a `./` target, or `None` when it escapes its package.
pub fn local_target(dir: &Path, target: &str) -> Option<PathBuf> {
    if !target.starts_with("./") {
        return None;
    }
    let cleaned = clean_specifier(target);
    let parts: Vec<&str> = cleaned[2..].split(['/', '\\']).collect();
    if parts
        .iter()
        .any(|s| matches!(*s, ".." | "." | "node_modules"))
    {
        return None;
    }
    let lower = target.to_ascii_lowercase();
    if lower.contains("%2f") || lower.contains("%5c") || lower.contains("%2e") {
        return None;
    }
    let file = resolve(dir, cleaned);
    if !inside(dir, &file) {
        return None;
    }
    if let (Ok(real_dir), Ok(real_file)) =
        (std::fs::canonicalize(dir), std::fs::canonicalize(&file))
    {
        if !inside(&real_dir, &real_file) {
            return None;
        }
    }
    Some(file)
}

pub fn clean_specifier(specifier: &str) -> &str {
    specifier.split('?').next().unwrap_or("")
}

/// `packageName(specifier)`.
pub fn package_name(specifier: &str) -> String {
    let parts: Vec<&str> = specifier.split('/').collect();
    if specifier.starts_with('@') {
        parts.iter().take(2).copied().collect::<Vec<_>>().join("/")
    } else {
        parts[0].to_string()
    }
}

/// `relativeSpecifier`: /^(?:\.{1,2})(?:\/|$)/.
pub fn relative_specifier(specifier: &str) -> bool {
    specifier == "."
        || specifier == ".."
        || specifier.starts_with("./")
        || specifier.starts_with("../")
}

pub fn file_exists(file: &Path) -> bool {
    is_file(file)
}

pub use json::{export_entry, map_entry};
