//! The repository-level checks of `no-unpackaged-files` and `component-packages`.

use crate::disk::{Disk, Kind};
use crate::paths::*;
use crate::tracked::tracked_files;
use crate::workspace::Root;
use rayon::prelude::*;
use std::path::Path;

const SKIPPED_DIRECTORIES: [&str; 4] = ["node_modules", "dist", "build", "coverage"];

pub fn trim_slashes(value: &str) -> String {
    let mut s = value;
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    s.trim_end_matches('/').to_string()
}

/// The repository's files, as sorted paths relative to the root: those Git tracks when the root is a
/// repository's root, else those on disk below packagesDir and the component roots.
pub fn repository_files(root: &Root) -> Vec<String> {
    files_in(root, trees(root))
}

/// As `repository_files`, but everything below the root when Git cannot say.
pub fn all_files(root: &Root) -> Vec<String> {
    files_in(root, vec![String::new()])
}

fn files_in(root: &Root, trees: Vec<String>) -> Vec<String> {
    let mut files = tracked_files(&root.dir).unwrap_or_else(|| {
        let mut files = Vec::new();
        for dir in trees {
            files_on_disk(root.disk, &root.dir.join(&dir), &dir, &mut files);
        }
        files
    });
    files.par_sort_unstable();
    files.dedup();
    files
}

/// The trees that these checks look at, relative to the root.
fn trees(root: &Root) -> Vec<String> {
    let mut trees = vec![relative(&root.dir, &root.packages)];
    trees.extend(root.component_roots.iter().cloned());
    for tree in &mut trees {
        if tree == "." {
            tree.clear();
        }
    }
    // Nothing outside the root is part of the repository.
    trees.retain(|tree| !tree.starts_with("..") && !Path::new(tree).is_absolute());
    trees
}

fn files_on_disk(disk: &Disk, dir: &Path, relative: &str, out: &mut Vec<String>) {
    for entry in disk.list(dir).iter() {
        let name = &*entry.name;
        if name.starts_with('.') || SKIPPED_DIRECTORIES.contains(&name) || entry.ignored {
            continue;
        }
        let relative = if relative.is_empty() {
            name.to_string()
        } else {
            format!("{relative}/{name}")
        };
        match entry.kind {
            Kind::Dir => files_on_disk(disk, &dir.join(name), &relative, out),
            Kind::File => out.push(relative),
            Kind::Other => {}
        }
    }
}

/// True when `relative` equals `prefix` or lies below it (POSIX, root-relative).
pub fn under_prefix(relative: &str, prefix: &str) -> bool {
    prefix.is_empty()
        || prefix == "."
        || relative
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

fn parent(path: &str) -> &str {
    path.rfind('/').map_or("", |slash| &path[..slash])
}

/// The index of the innermost component folder in the path of a directory (root-relative), when the
/// component rules apply there.
fn component_group(root: &Root, dir: &[&str], path: &str) -> Option<usize> {
    let group = dir
        .iter()
        .rposition(|part| root.component_folders.iter().any(|folder| folder == part))?;
    let exempt = dir
        .iter()
        .any(|part| (part.starts_with('@') && part.len() > 1) || *part == "__tests__");
    let covered = root
        .component_roots
        .iter()
        .any(|prefix| under_prefix(path, prefix));
    (!exempt && covered).then_some(group)
}

/// Whether TypeScript in `dir` is component source that no component package owns.
pub fn component_source(root: &Root, dir: &Path) -> bool {
    let path = relative(&root.dir, dir);
    let parts: Vec<&str> = segments(&path).collect();
    let Some(group) = component_group(root, &parts, &path) else {
        return false;
    };
    // A package.json anywhere below the component folder makes it a component package.
    !dir.ancestors()
        .take(parts.len() - group - 1)
        .any(|dir| root.disk.has(dir, "package.json"))
}

/// Component folders that are packages themselves, as the paths of their manifests.
pub fn component_group_packages<'f>(root: &Root, files: &'f [String]) -> Vec<&'f str> {
    files
        .par_iter()
        .filter(|file| {
            let Some(dir) = file.strip_suffix("/package.json") else {
                return false;
            };
            let parts: Vec<&str> = dir.split('/').collect();
            component_group(root, &parts, dir) == Some(parts.len() - 1)
                && root.disk.is_file(&root.dir.join(file))
        })
        .map(String::as_str)
        .collect()
}

/// Root-relative paths under packagesDir that no package.json owns.
pub fn unpackaged_files<'f>(root: &Root, files: &'f [String]) -> Vec<&'f str> {
    let packages = relative(&root.dir, &root.packages);
    if packages.is_empty() || packages.starts_with("..") || Path::new(&packages).is_absolute() {
        return Vec::new();
    }
    let allowed: Vec<String> = root
        .settings
        .allow_unpackaged_paths
        .iter()
        .flatten()
        .map(|path| trim_slashes(path))
        .collect();
    // The files are sorted, so most of a directory's files are together and share one answer.
    files
        .par_chunk_by(|a, b| parent(a) == parent(b))
        .filter(|files| {
            under_prefix(&files[0], &packages) && !owned(root, &packages, parent(&files[0]))
        })
        .flat_map_iter(|files| files.iter().map(String::as_str))
        .filter(|file| {
            !allowed.iter().any(|prefix| under_prefix(file, prefix))
                // Deleted but still in the index, or a submodule's directory.
                && root.disk.is_file(&root.dir.join(file))
        })
        .collect()
}

/// Whether a directory, or one above it below `packages`, is a package.
fn owned(root: &Root, packages: &str, mut directory: &str) -> bool {
    while directory.len() > packages.len() {
        if root.disk.has(&root.dir.join(directory), "package.json") {
            return true;
        }
        directory = parent(directory);
    }
    false
}
