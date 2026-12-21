//! Where a checked file is: its workspace root, the package that owns it, and what its directory says
//! about it. Everything here is worked out once per root or per directory, not once per file.

use crate::disk::{Disk, PackageInfo};
use crate::json::truthy;
use crate::layout::{self, trim_slashes};
use crate::paths::*;
use crate::rust::is_rust_package;
use crate::settings::Settings;
use dashmap::DashMap;
use rustc_hash::{FxBuildHasher, FxHashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const CODE_EXTENSIONS: [&str; 8] = ["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx"];

/// `/\.(?:[cm]?[jt]s|[jt]sx)$/` on a file name or target.
pub fn has_code_extension(name: &str) -> bool {
    strip_code_extension(name).is_some()
}

/// `name` without its code extension, when it has one.
pub fn strip_code_extension(name: &str) -> Option<&str> {
    let (stem, extension) = name.rsplit_once('.')?;
    CODE_EXTENSIONS.contains(&extension).then_some(stem)
}

/// What the nearest directories above a file say about its workspace root.
#[derive(Clone)]
enum Found {
    /// The nearest directory whose package.json has `workspaces`.
    Workspace(PathBuf),
    /// No such directory, but this is the nearest one with a `packages` folder.
    Packages(PathBuf),
    Nothing,
}

/// Finds workspace roots, looking at each directory once.
pub struct Roots<'a> {
    settings: &'a Settings,
    cwd: &'a Path,
    disk: &'a Disk,
    seen: FxHashMap<PathBuf, Found>,
}

impl<'a> Roots<'a> {
    pub fn new(settings: &'a Settings, cwd: &'a Path, disk: &'a Disk) -> Self {
        Roots {
            settings,
            cwd,
            disk,
            seen: FxHashMap::default(),
        }
    }

    /// The workspace root for the files directly in `dir`.
    pub fn of(&mut self, dir: &Path) -> PathBuf {
        if let Some(root) = &self.settings.root_dir {
            return resolve(self.cwd, root);
        }
        match self.search(dir) {
            Found::Workspace(root) | Found::Packages(root) => root,
            Found::Nothing => self.cwd.to_path_buf(),
        }
    }

    fn search(&mut self, dir: &Path) -> Found {
        let mut unknown = Vec::new();
        let mut found = Found::Nothing;
        for dir in dir.ancestors() {
            if let Some(known) = self.seen.get(dir) {
                found = known.clone();
                break;
            }
            if truthy(self.disk.package(dir).field("workspaces")) {
                found = Found::Workspace(dir.to_path_buf());
                self.seen.insert(dir.to_path_buf(), found.clone());
                break;
            }
            unknown.push(dir);
        }
        for dir in unknown.into_iter().rev() {
            if !matches!(found, Found::Workspace(_)) && self.disk.has(dir, "packages") {
                found = Found::Packages(dir.to_path_buf());
            }
            self.seen.insert(dir.to_path_buf(), found.clone());
        }
        found
    }
}

/// A workspace root and what the settings say about it.
pub struct Root<'a> {
    pub disk: &'a Disk,
    pub settings: &'a Settings,
    pub dir: PathBuf,
    pub packages: PathBuf,
    pub scope: String,
    /// The scope with its slash.
    pub scope_prefix: String,
    wrappers: PathBuf,
    pub component_roots: Vec<String>,
    pub component_folders: Vec<String>,
    /// Package names that were looked up, with what they lead to.
    resolved: DashMap<String, Option<Arc<PackageInfo>>, FxBuildHasher>,
}

impl<'a> Root<'a> {
    pub fn new(settings: &'a Settings, disk: &'a Disk, dir: PathBuf) -> Self {
        let packages = resolve(&dir, settings.packages_dir.as_deref().unwrap_or("packages"));
        let scope = settings.scope.as_deref().unwrap_or("@-");
        let scope = scope.strip_suffix('/').unwrap_or(scope).to_string();
        let component_roots = match &settings.component_roots {
            Some(roots) => roots.iter().map(|root| trim_slashes(root)).collect(),
            None => {
                let relative = relative(&dir, &packages);
                vec![if relative.is_empty() {
                    ".".to_string()
                } else {
                    relative
                }]
            }
        };
        let component_folders = settings
            .component_folders
            .clone()
            .unwrap_or_else(|| vec!["components".to_string(), "_components".to_string()]);
        Root {
            wrappers: resolve(
                &packages,
                settings.wrappers_dir.as_deref().unwrap_or("com/npmjs"),
            ),
            scope_prefix: format!("{scope}/"),
            disk,
            settings,
            dir,
            packages,
            scope,
            component_roots,
            component_folders,
            resolved: DashMap::default(),
        }
    }

    /// The name that a package in `dir` must have.
    pub fn expected_name(&self, dir: &Path) -> String {
        let path = relative(&self.packages, dir);
        let mut name = String::with_capacity(self.scope_prefix.len() + path.len());
        name.push_str(&self.scope_prefix);
        for (index, part) in segments(&path).enumerate() {
            if index > 0 {
                name.push('.');
            }
            name.push_str(unmarked(part));
        }
        name
    }

    /// The package that `name` names: the one at its path, with or without a mark on each segment.
    pub fn resolve_package(&self, name: &str) -> Option<Arc<PackageInfo>> {
        if let Some(found) = self.resolved.get(name) {
            return found.clone();
        }
        let found = self.find_package(name);
        self.resolved.insert(name.to_string(), found.clone());
        found
    }

    fn find_package(&self, name: &str) -> Option<Arc<PackageInfo>> {
        let rest = name.strip_prefix(&self.scope_prefix)?;
        // Never let malformed names or subpaths escape packagesDir.
        if rest
            .split('.')
            .any(|part| part.is_empty() || part.contains(['/', '\\']))
        {
            return None;
        }
        let mut candidates = vec![self.packages.clone()];
        for part in rest.split('.') {
            candidates = candidates
                .iter()
                .flat_map(|dir| ["", "+", "@"].map(|mark| dir.join(format!("{mark}{part}"))))
                .filter(|dir| self.disk.is_dir(dir))
                .collect();
        }
        candidates
            .iter()
            .map(|dir| self.disk.package(dir))
            .find(|package| package.name.as_deref() == Some(name))
    }

    /// `target` relative to the root, for messages.
    pub fn relative(&self, target: &Path) -> String {
        relative(&self.dir, target)
    }

    /// Whether a package directory belongs to a detached package.
    pub fn detached(&self, dir: &Path) -> bool {
        inside(&self.packages, dir)
            && segments(&relative(&self.packages, dir)).any(|part| part.starts_with('+'))
    }
}

/// A path segment without the `+` or `@` that marks its directory.
pub fn unmarked(segment: &str) -> &str {
    segment.strip_prefix(['+', '@']).unwrap_or(segment)
}

/// A directory that holds checked files.
pub struct Dir<'a> {
    pub root: &'a Root<'a>,
    pub path: PathBuf,
    /// Inside the workspace root.
    pub in_root: bool,
    /// Inside packagesDir.
    pub in_packages: bool,
    pub owner: Option<Arc<PackageInfo>>,
    /// The owner is a package under packagesDir.
    pub managed: bool,
    /// The path from the owner to here, empty for the owner's own directory.
    pub relative: String,
    pub ignored: bool,
    pub test: bool,
    pub src: bool,
    /// In a `+/` public export tree.
    pub public: bool,
    pub wrapper: bool,
    pub detached: bool,
    /// TypeScript here is component source outside a component package.
    pub component_source: bool,
}

impl<'a> Dir<'a> {
    pub fn new(root: &'a Root<'a>, path: PathBuf) -> Dir<'a> {
        let disk = root.disk;
        let in_root = inside(&root.dir, &path);
        let owner = path
            .ancestors()
            .take_while(|dir| inside(&root.dir, dir))
            .find(|dir| disk.has(dir, "package.json"))
            .map(|dir| disk.package(dir));
        let managed = owner
            .as_ref()
            .is_some_and(|owner| inside(&root.packages, &owner.dir));
        let relative_dir = owner
            .as_ref()
            .map(|owner| relative(&owner.dir, &path))
            .unwrap_or_default();
        let owner_path = owner
            .as_ref()
            .map(|owner| relative(&root.packages, &owner.dir))
            .unwrap_or_default();
        let first = segments(&relative_dir).next();
        let ignored =
            segments(&relative_dir).any(|part| part.starts_with(['@', '.']) || part == "generated");
        let test = segments(&relative_dir)
            .chain(segments(&owner_path))
            .any(|part| part == "__tests__");
        let public = first == Some("+");
        let detached = managed && segments(&owner_path).any(|part| part.starts_with('+'));
        Dir {
            in_packages: inside(&root.packages, &path),
            ignored,
            test,
            src: root.settings.allow_source_directory == Some(true)
                && first == Some("src")
                && !owner
                    .as_ref()
                    .is_some_and(|owner| is_rust_package(root, owner)),
            public,
            wrapper: owner
                .as_ref()
                .is_some_and(|owner| inside(&root.wrappers, &owner.dir)),
            detached,
            component_source: in_root && layout::component_source(root, &path),
            relative: relative_dir,
            in_root,
            owner,
            managed,
            root,
            path,
        }
    }

    /// Whether the rules for a package's code apply here.
    pub fn active(&self) -> bool {
        self.managed && !self.ignored
    }

    pub fn at_root(&self) -> bool {
        self.path == self.root.dir
    }
}

/// The file of a `./` target of the package in `dir`, or `None` when it escapes its package.
pub fn local_target(disk: &Disk, dir: &Path, target: &str) -> Option<PathBuf> {
    let cleaned = clean_specifier(target).strip_prefix("./")?;
    if cleaned
        .split(['/', '\\'])
        .any(|part| matches!(part, ".." | "." | "node_modules"))
    {
        return None;
    }
    if target.contains('%') {
        let lower = target.to_ascii_lowercase();
        if ["%2f", "%5c", "%2e"]
            .iter()
            .any(|code| lower.contains(code))
        {
            return None;
        }
    }
    let file = resolve(dir, cleaned);
    (inside(dir, &file) && disk.escapes(dir, &file) != Some(true)).then_some(file)
}

pub fn clean_specifier(specifier: &str) -> &str {
    specifier.split('?').next().unwrap_or("")
}

/// The package that a bare specifier names: `a/b` is in `a`, `@a/b/c` in `@a/b`.
pub fn package_name(specifier: &str) -> &str {
    let slashes = if specifier.starts_with('@') { 2 } else { 1 };
    match specifier.match_indices('/').nth(slashes - 1) {
        Some((end, _)) => &specifier[..end],
        None => specifier,
    }
}

/// `/^\.{1,2}(?:\/|$)/`.
pub fn relative_specifier(specifier: &str) -> bool {
    specifier == "."
        || specifier == ".."
        || specifier.starts_with("./")
        || specifier.starts_with("../")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_names_of_specifiers() {
        for (specifier, expected) in [
            ("a", "a"),
            ("a/b/c", "a"),
            ("@a/b", "@a/b"),
            ("@a/b/c/d", "@a/b"),
            ("@a", "@a"),
        ] {
            assert_eq!(package_name(specifier), expected);
        }
    }

    #[test]
    fn code_extensions() {
        assert_eq!(strip_code_extension("+.ts"), Some("+"));
        assert_eq!(strip_code_extension("a.d.mts"), Some("a.d"));
        for name in ["a.json", "ts", "a.tsx.snap", "a.mjsx", ""] {
            assert!(!has_code_extension(name), "{name}");
        }
    }
}
