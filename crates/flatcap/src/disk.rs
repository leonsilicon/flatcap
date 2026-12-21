//! What is on disk, read once per run. A walk lists every directory it enters and parses the manifests
//! it finds there; from then on, whether a path exists is answered from those listings. A path in a
//! directory no walk entered (gitignored, `node_modules`, behind a symlink) is looked up on disk.

use crate::json::is_object;
use dashmap::DashMap;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::overrides::Override;
use rustc_hash::FxBuildHasher;
use serde_json::Value;
use std::cell::RefCell;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    /// A symlink, socket or anything else: only the file system can say what it leads to.
    Other,
}

#[derive(Debug)]
pub struct Entry {
    pub name: Box<str>,
    pub kind: Kind,
    /// A directory that `.gitignore` leaves out of the walk.
    pub ignored: bool,
}

/// The entries of one directory, sorted by name.
#[derive(Debug, Default)]
pub struct Listing(Vec<Entry>);

impl Listing {
    fn read(dir: &Path) -> std::io::Result<Listing> {
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let kind = match entry.file_type() {
                Ok(t) if t.is_file() => Kind::File,
                Ok(t) if t.is_dir() => Kind::Dir,
                _ => Kind::Other,
            };
            entries.push(Entry {
                name: entry.file_name().to_string_lossy().into(),
                kind,
                ignored: false,
            });
        }
        entries.sort_unstable_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
        Ok(Listing(entries))
    }

    pub fn get(&self, name: &str) -> Option<&Entry> {
        self.0
            .binary_search_by(|entry| entry.name.as_bytes().cmp(name.as_bytes()))
            .ok()
            .map(|index| &self.0[index])
    }

    pub fn iter(&self) -> impl Iterator<Item = &Entry> {
        self.0.iter()
    }

    pub fn dirs(&self) -> impl Iterator<Item = &Entry> {
        self.0.iter().filter(|entry| entry.kind == Kind::Dir)
    }
}

/// A directory with the package.json in it, when there is one that holds a JSON object.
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

/// A Cargo.toml that parses.
#[derive(Debug)]
pub struct CargoToml {
    pub text: String,
    pub table: toml::Table,
}

/// Keyed by the path's bytes: hashing a `Path` parses it into components first.
type ByPath<T> = DashMap<Box<[u8]>, T, FxBuildHasher>;

fn key(path: &Path) -> &[u8] {
    path.as_os_str().as_encoded_bytes()
}

#[derive(Default)]
pub struct Disk {
    listings: ByPath<Arc<Listing>>,
    packages: ByPath<Arc<PackageInfo>>,
    cargos: ByPath<Option<Arc<CargoToml>>>,
    unread: Mutex<Vec<PathBuf>>,
}

fn stat(path: &Path) -> Option<Kind> {
    let metadata = std::fs::metadata(path).ok()?;
    Some(if metadata.is_file() {
        Kind::File
    } else if metadata.is_dir() {
        Kind::Dir
    } else {
        Kind::Other
    })
}

impl Disk {
    /// The directories that a walk could not list, taken once.
    pub fn take_unread(&self) -> Vec<PathBuf> {
        std::mem::take(&mut *self.unread.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn listed(&self, dir: &Path) -> Option<Arc<Listing>> {
        self.listings.get(key(dir)).map(|l| l.clone())
    }

    /// The entries of `dir`, empty when it cannot be read.
    pub fn list(&self, dir: &Path) -> Arc<Listing> {
        if let Some(found) = self.listed(dir) {
            return found;
        }
        match Listing::read(dir) {
            Ok(listing) => self.keep(dir, listing),
            Err(_) => Arc::default(),
        }
    }

    fn keep(&self, dir: &Path, listing: Listing) -> Arc<Listing> {
        let listing = Arc::new(listing);
        self.listings.insert(key(dir).into(), listing.clone());
        listing
    }

    /// What a normalized absolute path leads to, symlinks followed. Names are case-sensitive in a listed
    /// directory on every platform, so a check on macOS finds what one on Linux would.
    pub fn kind(&self, path: &Path) -> Option<Kind> {
        match (path.parent(), path.file_name()) {
            (Some(dir), Some(name)) => self.kind_in(dir, name.to_str(), || path.to_path_buf()),
            _ => stat(path),
        }
    }

    fn kind_in(
        &self,
        dir: &Path,
        name: Option<&str>,
        path: impl FnOnce() -> PathBuf,
    ) -> Option<Kind> {
        // Unicode names may be stored in another normal form than they are written in.
        let Some(name) = name.filter(|name| name.is_ascii()) else {
            return stat(&path());
        };
        if let Some(listing) = self.listings.get(key(dir)) {
            return match listing.get(name).map(|entry| entry.kind) {
                Some(Kind::Other) => stat(&path()),
                known => known,
            };
        }
        // The directory was not entered; its parent may show that it does not exist.
        if let (Some(parent), Some(own)) = (dir.parent(), dir.file_name().and_then(|n| n.to_str()))
        {
            if own.is_ascii() {
                if let Some(listing) = self.listings.get(key(parent)) {
                    if matches!(
                        listing.get(own).map(|entry| entry.kind),
                        None | Some(Kind::File)
                    ) {
                        return None;
                    }
                }
            }
        }
        stat(&path())
    }

    pub fn is_file(&self, path: &Path) -> bool {
        self.kind(path) == Some(Kind::File)
    }

    pub fn is_dir(&self, path: &Path) -> bool {
        self.kind(path) == Some(Kind::Dir)
    }

    pub fn exists(&self, path: &Path) -> bool {
        self.kind(path).is_some()
    }

    /// Whether `dir` has an entry called `name`.
    pub fn has(&self, dir: &Path, name: &str) -> bool {
        self.kind_in(dir, Some(name), || dir.join(name)).is_some()
    }

    pub fn has_file(&self, dir: &Path, name: &str) -> bool {
        self.kind_in(dir, Some(name), || dir.join(name)) == Some(Kind::File)
    }

    /// Whether `path`, which is lexically inside `dir`, leads out of it through a symlink. `None` when
    /// it does not exist.
    pub fn escapes(&self, dir: &Path, path: &Path) -> Option<bool> {
        if self.plainly_inside(dir, path) {
            return Some(false);
        }
        let file = std::fs::canonicalize(path).ok()?;
        let dir = std::fs::canonicalize(dir).ok()?;
        Some(!file.starts_with(dir))
    }

    /// True when every step from `dir` to `path` is listed and none of them is a symlink.
    fn plainly_inside(&self, dir: &Path, path: &Path) -> bool {
        let mut current = path;
        while current != dir {
            let (Some(parent), Some(name)) = (
                current.parent(),
                current.file_name().and_then(|n| n.to_str()),
            ) else {
                return false;
            };
            let plain = self.listings.get(key(parent)).is_some_and(|listing| {
                listing
                    .get(name)
                    .is_some_and(|entry| entry.kind != Kind::Other)
            });
            if !plain {
                return false;
            }
            current = parent;
        }
        true
    }

    /// The package.json of `dir`, read once.
    pub fn package(&self, dir: &Path) -> Arc<PackageInfo> {
        if let Some(found) = self.packages.get(key(dir)) {
            return found.clone();
        }
        let manifest = if self.has(dir, "package.json") {
            read_text(&dir.join("package.json"), |text| {
                serde_json::from_str::<Value>(text)
                    .ok()
                    .filter(|value| is_object(Some(value)))
            })
            .flatten()
        } else {
            None
        };
        let name = match manifest.as_ref().and_then(|m| m.get("name")) {
            None | Some(Value::Null) => None,
            Some(Value::String(name)) => Some(name.clone()),
            Some(other) => Some(other.to_string()),
        };
        let info = Arc::new(PackageInfo {
            dir: dir.to_path_buf(),
            manifest,
            name,
        });
        self.packages.entry(key(dir).into()).or_insert(info).clone()
    }

    /// The Cargo.toml of `dir`, read once. `None` when it is missing or does not parse.
    pub fn cargo(&self, dir: &Path) -> Option<Arc<CargoToml>> {
        if let Some(found) = self.cargos.get(key(dir)) {
            return found.clone();
        }
        let cargo = if self.has_file(dir, "Cargo.toml") {
            read_text(&dir.join("Cargo.toml"), |text| {
                let table = text.parse::<toml::Table>().ok()?;
                Some(Arc::new(CargoToml {
                    text: text.to_string(),
                    table,
                }))
            })
            .flatten()
        } else {
            None
        };
        self.cargos.entry(key(dir).into()).or_insert(cargo).clone()
    }
}

thread_local! {
    static BUFFER: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Calls `with` on the bytes of a file, read into a buffer that each thread reuses. `None` when the file
/// cannot be read.
pub fn read_bytes<T>(path: &Path, with: impl FnOnce(&[u8]) -> T) -> Option<T> {
    let mut buffer = BUFFER.with(RefCell::take);
    buffer.clear();
    let read = File::open(path).and_then(|mut file| fill(&mut file, &mut buffer));
    let result = read.is_ok().then(|| with(&buffer));
    // One huge file should not keep its memory for the rest of the run.
    if buffer.capacity() <= 4 << 20 {
        BUFFER.with(|slot| slot.replace(buffer));
    }
    result
}

/// `read_to_end` without asking for the file's size first.
fn fill(file: &mut File, buffer: &mut Vec<u8>) -> std::io::Result<()> {
    let mut length = 0;
    loop {
        if buffer.len() - length < 4096 {
            buffer.resize((buffer.len() * 2).max(64 << 10), 0);
        }
        match file.read(&mut buffer[length..]) {
            Ok(0) => break,
            Ok(read) => length += read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    buffer.truncate(length);
    Ok(())
}

/// Calls `with` on the text of a file. `None` when it cannot be read or is not UTF-8.
pub fn read_text<T>(path: &Path, with: impl FnOnce(&str) -> T) -> Option<T> {
    read_bytes(path, |bytes| std::str::from_utf8(bytes).ok().map(with)).flatten()
}

/// The ignore files that apply in a directory, nearest first.
#[derive(Default)]
struct Ignores {
    parent: Option<Arc<Ignores>>,
    ignore: Option<Gitignore>,
    gitignore: Option<Gitignore>,
    /// A repository's root: `.gitignore` files above it are another repository's.
    repository: bool,
}

impl Ignores {
    fn matches(&self, path: &Path, is_dir: bool) -> bool {
        let mut git = None;
        let mut same_repository = true;
        let mut node = Some(self);
        while let Some(ignores) = node {
            if let Some(matcher) = &ignores.ignore {
                let found = matcher.matched(path, is_dir);
                if !found.is_none() {
                    // `.ignore` outranks every `.gitignore`.
                    return found.is_ignore();
                }
            }
            if let Some(matcher) = &ignores.gitignore {
                if same_repository && git.is_none() {
                    let found = matcher.matched(path, is_dir);
                    if !found.is_none() {
                        git = Some(found.is_ignore());
                    }
                }
            }
            same_repository &= !ignores.repository;
            node = ignores.parent.as_deref();
        }
        git.unwrap_or(false)
    }

    /// The ignore files of `dir` on top of its parent's.
    fn enter(parent: &Arc<Ignores>, dir: &Path, listing: &Listing) -> Arc<Ignores> {
        let load = |name: &str| {
            listing.get(name)?;
            let mut builder = GitignoreBuilder::new(dir);
            // A line that is no valid glob is skipped, as Git skips it.
            builder.add(dir.join(name));
            builder.build().ok().filter(|matcher| !matcher.is_empty())
        };
        let (ignore, gitignore) = (load(".ignore"), load(".gitignore"));
        let repository = listing.get(".git").is_some();
        if ignore.is_none() && gitignore.is_none() && !repository {
            return parent.clone();
        }
        Arc::new(Ignores {
            parent: Some(parent.clone()),
            ignore,
            gitignore,
            repository,
        })
    }
}

/// What a walk looks for.
pub struct Walk<'a> {
    pub disk: &'a Disk,
    /// Patterns of files that are not checked.
    pub excluded: &'a Override,
    /// Trees whose directories are listed even where `excluded` leaves out their files.
    pub needed: &'a [PathBuf],
    /// The workspace root: ignore files from here down to the start of the walk apply too.
    pub root: &'a Path,
    /// Whether to collect files to check, by name.
    pub wanted: Option<fn(&str) -> bool>,
    pub cargo: bool,
}

/// The files of one directory to check.
pub struct Checked {
    pub dir: PathBuf,
    pub names: Vec<Box<str>>,
}

impl Walk<'_> {
    /// Lists `start` and everything below it that Git does not ignore, reading each manifest on the way.
    /// Returns the files to check.
    pub fn run(&self, start: &Path) -> Vec<Checked> {
        let mut ignores = Arc::new(Ignores::default());
        let mut above: Vec<&Path> = start
            .ancestors()
            .skip(1)
            .take_while(|dir| dir.starts_with(self.root))
            .collect();
        above.reverse();
        for dir in above {
            ignores = Ignores::enter(&ignores, dir, &self.disk.list(dir));
        }
        let found = Mutex::new(Vec::new());
        rayon::scope(|scope| self.visit(scope, start.to_path_buf(), ignores, true, &found));
        found.into_inner().unwrap_or_else(|e| e.into_inner())
    }

    fn needs(&self, dir: &Path) -> bool {
        self.needed
            .iter()
            .any(|tree| dir.starts_with(tree) || tree.starts_with(dir))
    }

    fn visit<'s>(
        &'s self,
        scope: &rayon::Scope<'s>,
        dir: PathBuf,
        ignores: Arc<Ignores>,
        selected: bool,
        found: &'s Mutex<Vec<Checked>>,
    ) {
        let Ok(mut listing) = Listing::read(&dir) else {
            let unread = self.disk.unread.lock();
            unread.unwrap_or_else(|e| e.into_inner()).push(dir);
            return;
        };
        let ignores = Ignores::enter(&ignores, &dir, &listing);
        let mut names = Vec::new();
        for entry in &mut listing.0 {
            match entry.kind {
                Kind::Dir if !matches!(&*entry.name, "node_modules" | ".git") => {
                    let path = dir.join(&*entry.name);
                    if ignores.matches(&path, true) {
                        entry.ignored = true;
                        continue;
                    }
                    let selected = selected && !self.excluded.matched(&path, true).is_ignore();
                    if selected || self.needs(&path) {
                        let ignores = ignores.clone();
                        scope.spawn(move |scope| self.visit(scope, path, ignores, selected, found));
                    }
                }
                Kind::File if selected && self.wanted.is_some_and(|wanted| wanted(&entry.name)) => {
                    let path = dir.join(&*entry.name);
                    if !ignores.matches(&path, false)
                        && !self.excluded.matched(&path, false).is_ignore()
                    {
                        names.push(entry.name.clone());
                    }
                }
                _ => {}
            }
        }
        let package = listing.get("package.json").is_some();
        let cargo = self.cargo && listing.get("Cargo.toml").is_some();
        self.disk.keep(&dir, listing);
        if package {
            self.disk.package(&dir);
        }
        if cargo {
            self.disk.cargo(&dir);
        }
        if !names.is_empty() {
            found
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(Checked { dir, names });
        }
    }
}
