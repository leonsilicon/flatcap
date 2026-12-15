//! Lexical path helpers with the semantics of Node's `path` module (POSIX).

use std::path::{Component, Path, PathBuf};

/// `path.normalize` for an absolute path: drops `.` and folds `..`.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `path.resolve(base, rel)`: `rel` may be absolute.
pub fn resolve(base: &Path, rel: &str) -> PathBuf {
    let rel = Path::new(rel);
    if rel.is_absolute() {
        normalize(rel)
    } else {
        normalize(&base.join(rel))
    }
}

/// `path.relative(from, to)` for normalized absolute paths, with `/` separators.
pub fn relative(from: &Path, to: &Path) -> String {
    let from: Vec<_> = from.components().collect();
    let to: Vec<_> = to.components().collect();
    let common = from
        .iter()
        .zip(to.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let mut parts: Vec<String> = Vec::new();
    for _ in common..from.len() {
        parts.push("..".to_string());
    }
    for component in &to[common..] {
        parts.push(component.as_os_str().to_string_lossy().into_owned());
    }
    parts.join("/")
}

/// The plugin's `inside(root, file)`.
pub fn inside(root: &Path, file: &Path) -> bool {
    let relative = relative(root, file);
    relative.is_empty()
        || (relative != ".." && !relative.starts_with("../") && !Path::new(&relative).is_absolute())
}

/// The plugin's `segments(file)`: the non-empty parts of a `/`-separated path.
pub fn segments(path: &str) -> Vec<String> {
    path.split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `path.dirname` as a string-level operation on a relative path (`a/b.ts` -> `a`, `b.ts` -> `.`).
pub fn dirname_str(path: &str) -> String {
    match path.rfind('/') {
        None => ".".to_string(),
        Some(0) => "/".to_string(),
        Some(index) => path[..index].to_string(),
    }
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `fs.readdirSync(dir, { withFileTypes: true })`: libuv returns the names sorted.
pub fn read_dir_sorted(dir: &Path) -> Vec<(String, std::fs::FileType)> {
    let mut entries: Vec<(String, std::fs::FileType)> = match std::fs::read_dir(dir) {
        Ok(iter) => iter
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                e.file_type()
                    .ok()
                    .map(|t| (e.file_name().to_string_lossy().into_owned(), t))
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    entries
}

pub fn is_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file())
        .unwrap_or(false)
}

pub fn is_dir(path: &Path) -> bool {
    std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false)
}

/// `fs.existsSync`.
pub fn exists(path: &Path) -> bool {
    std::fs::metadata(path).is_ok()
}
