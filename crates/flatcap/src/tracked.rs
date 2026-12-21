//! The files Git tracks, read from the repository's index.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The tracked files of the repository whose root is `root`, as paths relative to it, or `None` when
/// `root` is not a repository's root.
pub fn tracked_files(root: &Path) -> Option<Vec<String>> {
    let git = root.join(".git");
    let metadata = std::fs::metadata(&git).ok()?;
    // Git hooks point these at another index, and Git knows best what they mean together.
    let redirected = [
        "GIT_DIR",
        "GIT_INDEX_FILE",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
    ]
    .iter()
    .any(|name| std::env::var_os(name).is_some());
    if !redirected {
        let directory = if metadata.is_dir() {
            Some(git)
        } else {
            linked_directory(root, &git)
        };
        let files = directory
            .and_then(|dir| std::fs::read(dir.join("index")).ok())
            .and_then(|bytes| parse_index(&bytes));
        if files.is_some() {
            return files;
        }
    }
    ask_git(root)
}

/// The Git directory that a worktree's or submodule's `.git` file names.
fn linked_directory(root: &Path, file: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(file).ok()?;
    Some(root.join(text.strip_prefix("gitdir:")?.trim()))
}

fn ask_git(root: &Path) -> Option<Vec<String>> {
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .ok()?;
        output.status.success().then_some(output.stdout)
    };
    let top = git(&["rev-parse", "--show-toplevel"])?;
    let top = std::fs::canonicalize(String::from_utf8_lossy(&top).trim()).ok()?;
    if top != std::fs::canonicalize(root).ok()? {
        return None;
    }
    Some(
        String::from_utf8_lossy(&git(&["ls-files", "-z", "--cached"])?)
            .split('\0')
            .filter(|file| !file.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

/// The paths in a Git index (gitformat-index, versions 2 to 4), or `None` for one that only Git should
/// read: a split or sparse index, SHA-256 object names, or anything that is not laid out as expected.
fn parse_index(bytes: &[u8]) -> Option<Vec<String>> {
    const HASH: usize = 20;
    let u16_at = |at: usize| Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    if bytes.get(..4)? != b"DIRC" {
        return None;
    }
    let version = u32_at(4)?;
    if !(2..=4).contains(&version) {
        return None;
    }
    let count = u32_at(8)? as usize;
    // Every entry takes at least 62 bytes, so a corrupt count cannot ask for more memory than that.
    let mut files: Vec<String> = Vec::with_capacity(count.min(bytes.len() / 62));
    let mut path: Vec<u8> = Vec::new();
    let mut at = 12;
    for _ in 0..count {
        // Ten 32-bit stat fields, the object name, then the flags.
        let flags = u16_at(at + 40 + HASH)?;
        let mut name = at + 42 + HASH;
        if flags & 0x4000 != 0 {
            if version == 2 {
                return None;
            }
            name += 2;
        }
        if version == 4 {
            // A path is the previous one with some bytes cut off its end and others added.
            let mut cut = 0usize;
            loop {
                let byte = *bytes.get(name)?;
                name += 1;
                cut = cut.checked_add((byte & 0x7f) as usize)?;
                if byte & 0x80 == 0 {
                    break;
                }
                cut = cut.checked_add(1)?.checked_mul(128)?;
            }
            path.truncate(path.len().checked_sub(cut)?);
        } else {
            path.clear();
        }
        let length = memchr::memchr(0, bytes.get(name..)?)?;
        path.extend_from_slice(&bytes[name..name + length]);
        let recorded = (flags & 0x0fff) as usize;
        if path.is_empty() || recorded != path.len().min(0x0fff) {
            return None;
        }
        at = if version == 4 {
            name + length + 1
        } else {
            // One to eight NULs pad the entry to a multiple of eight bytes.
            at + ((name + length - at) / 8 + 1) * 8
        };
        let file = String::from_utf8_lossy(&path);
        // A conflicted file has an entry for each side.
        if files.last().is_none_or(|last| *last != file) {
            files.push(file.into_owned());
        }
    }
    // Extensions, then the checksum. One whose name starts with a lowercase letter changes what the
    // entries mean.
    let end = bytes.len().checked_sub(HASH)?;
    while at < end {
        if !bytes[at].is_ascii_uppercase() {
            return None;
        }
        at = at.checked_add(8 + u32_at(at + 4)? as usize)?;
    }
    (at == end).then_some(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn git(root: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(root)
            .env_remove("GIT_DIR")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        assert!(status.status.success(), "{args:?}: {status:?}");
    }

    fn repository() -> (tempfile::TempDir, Vec<String>) {
        let dir = tempfile::tempdir().unwrap();
        // Every length modulo eight, for the padding.
        let mut files: Vec<String> = (0..40)
            .map(|i| {
                format!(
                    "packages/{}/{}.ts",
                    "p".repeat(i % 9 + 1),
                    "n".repeat(i + 1)
                )
            })
            .collect();
        files.sort();
        git(dir.path(), &["init", "-q"]);
        for file in &files {
            let path = dir.path().join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        }
        git(dir.path(), &["add", "."]);
        (dir, files)
    }

    fn index(root: &Path) -> Vec<u8> {
        fs::read(root.join(".git/index")).unwrap()
    }

    #[test]
    fn every_index_version_lists_what_git_lists() {
        let (dir, files) = repository();
        for version in ["2", "3", "4"] {
            git(dir.path(), &["update-index", "--index-version", version]);
            assert_eq!(parse_index(&index(dir.path())), Some(files.clone()));
            assert_eq!(ask_git(dir.path()), Some(files.clone()));
        }
    }

    #[test]
    fn an_index_only_git_can_read_is_left_to_git() {
        let (dir, files) = repository();
        git(dir.path(), &["update-index", "--split-index"]);
        assert_eq!(parse_index(&index(dir.path())), None);
        assert_eq!(tracked_files(dir.path()), Some(files));
    }

    #[test]
    fn a_damaged_index_is_refused_without_a_panic() {
        let (dir, _) = repository();
        let bytes = index(dir.path());
        for length in 0..bytes.len() {
            assert_eq!(parse_index(&bytes[..length]), None, "{length}");
        }
        for at in 0..bytes.len() {
            let mut damaged = bytes.clone();
            damaged[at] ^= 0xff;
            let _ = parse_index(&damaged);
        }
    }

    #[test]
    fn a_directory_inside_a_repository_is_not_its_root() {
        let (dir, _) = repository();
        assert_eq!(tracked_files(&dir.path().join("packages")), None);
    }

    #[test]
    fn a_linked_worktree_has_its_own_index() {
        let (dir, files) = repository();
        git(dir.path(), &["commit", "-qm", "files"]);
        let other = tempfile::tempdir().unwrap();
        let tree = other.path().join("tree");
        git(
            dir.path(),
            &["worktree", "add", "-q", tree.to_str().unwrap()],
        );
        assert_eq!(tracked_files(&tree), Some(files));
    }
}
