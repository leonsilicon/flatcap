//! Lexical path helpers with the semantics of Node's `path` module (POSIX).

use std::path::{Component, Path, PathBuf};

/// `path.normalize` for an absolute path: drops `.` and folds `..`.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::with_capacity(path.as_os_str().len());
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
    normalize(&base.join(rel))
}

/// `path.relative(from, to)` for normalized absolute paths, with `/` separators.
pub fn relative(from: &Path, to: &Path) -> String {
    if let Ok(rest) = to.strip_prefix(from) {
        return rest.to_string_lossy().into_owned();
    }
    let common = from
        .components()
        .zip(to.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut out = String::new();
    for _ in from.components().skip(common) {
        out.push_str("../");
    }
    for component in to.components().skip(common) {
        out.push_str(&component.as_os_str().to_string_lossy());
        out.push('/');
    }
    out.pop();
    out
}

/// Whether `file` is `root` or inside it, for normalized absolute paths.
pub fn inside(root: &Path, file: &Path) -> bool {
    file.starts_with(root)
}

/// The non-empty parts of a `/`-separated path.
pub fn segments(path: &str) -> impl Iterator<Item = &str> {
    path.split('/').filter(|part| !part.is_empty())
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths() {
        for (from, to, expected) in [
            ("/a", "/a", ""),
            ("/a", "/a/b/c", "b/c"),
            ("/a/b", "/a", ".."),
            ("/a/b", "/a/bc/d", "../bc/d"),
            ("/a/b/c", "/d", "../../../d"),
            ("/", "/a", "a"),
        ] {
            assert_eq!(relative(Path::new(from), Path::new(to)), expected);
        }
    }

    #[test]
    fn a_sibling_with_the_same_prefix_is_not_inside() {
        assert!(inside(Path::new("/a/b"), Path::new("/a/b")));
        assert!(inside(Path::new("/a/b"), Path::new("/a/b/c")));
        assert!(!inside(Path::new("/a/b"), Path::new("/a/bc")));
        assert!(!inside(Path::new("/a/b"), Path::new("/a")));
    }

    #[test]
    fn resolved_paths() {
        assert_eq!(resolve(Path::new("/a/b"), "../c/./d/"), Path::new("/a/c/d"));
        assert_eq!(resolve(Path::new("/a"), "/b/../c"), Path::new("/c"));
    }
}
