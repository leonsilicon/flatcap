//! Flatcap's architecture checks in one parallel pass over a workspace.
//!
//! A run first walks the directories it was given, listing them and reading their manifests into `Disk`.
//! Everything after that runs in parallel over what the walk found: the source files, the packages, the
//! repository's layout and the Rust crates.

pub mod condition;
pub mod crates;
pub mod directives;
pub mod disk;
pub mod facts;
pub mod fix;
pub mod generated;
pub mod graph;
pub mod json;
pub mod layout;
pub mod manifest;
pub mod modules;
mod outside;
pub mod paths;
pub mod resolve;
mod resolve_cargo;
mod resolve_cfg;
mod resolve_facts;
mod resolve_scan;
pub mod rules;
pub mod rust;
pub mod settings;
pub mod slices;
pub mod switches;
mod tracked;
pub mod workspace;

use disk::{read_text, Checked, Disk, Kind, PackageInfo, Walk};
use ignore::overrides::Override;
use oxc_allocator::Allocator;
use rayon::prelude::*;
use rust::Scan;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use workspace::{has_code_extension, Dir, Root, Roots};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub file: String,
    pub rule_id: String,
    pub message_id: String,
    pub message: String,
    pub line: usize,
    pub column: usize,
    pub end_line: usize,
    pub end_column: usize,
    /// Byte offsets into the file, which is what Oxlint reports.
    pub start: u32,
    pub end: u32,
    #[serde(skip)]
    pub fix: Option<fix::Fix>,
}

/// Line and UTF-16 column (both 1-based) of a byte offset, as ESLint reports them.
pub(crate) struct LineIndex {
    starts: Vec<usize>,
}

impl LineIndex {
    pub(crate) fn new(text: &str) -> Self {
        let mut starts = vec![0];
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\n' => starts.push(i + 1),
                b'\r' => {
                    if bytes.get(i + 1) == Some(&b'\n') {
                        i += 1;
                    }
                    starts.push(i + 1);
                }
                0xE2 if bytes.get(i + 1) == Some(&0x80)
                    && matches!(bytes.get(i + 2), Some(0xA8) | Some(0xA9)) =>
                {
                    starts.push(i + 3);
                    i += 2;
                }
                _ => {}
            }
            i += 1;
        }
        LineIndex { starts }
    }

    pub(crate) fn position(&self, text: &str, offset: usize) -> (usize, usize) {
        let offset = offset.min(text.len());
        let line = self.starts.partition_point(|&s| s <= offset) - 1;
        let column = text[self.starts[line]..offset].encode_utf16().count() + 1;
        (line + 1, column)
    }
}

/// The rules that look at a source file's code or place.
const SOURCE_RULES: [&str; 14] = [
    "component-packages",
    "flat-package-files",
    "generated-files",
    "no-cross-package-reexports",
    "no-encapsulation-violating-imports",
    "no-export-from-private-file",
    "no-relative-imports",
    "no-undeclared-dependencies",
    "no-unresolved-imports",
    "no-workspace-import-bypass",
    "package-name",
    "package-name-matches-path",
    "private-script-files",
    "public-entrypoints",
];

/// The rules to report.
#[derive(Debug, Default)]
pub struct Rules(Option<Vec<String>>);

impl Rules {
    /// The rules that the arguments name, with or without `flatcap/`; all of them when there are none.
    pub fn select(args: &[String]) -> Result<Rules, String> {
        if args.is_empty() {
            return Ok(Rules(None));
        }
        let mut selected = Vec::new();
        for arg in args {
            let name = arg.strip_prefix("flatcap/").unwrap_or(arg);
            if name == "rust-resolve" {
                selected.extend(resolve::RULES.map(str::to_string));
            } else if SOURCE_RULES.contains(&name)
                || matches!(name, "package-manifest" | "no-unpackaged-files")
                || graph::RULES.contains(&name)
                || modules::RULES.contains(&name)
                || resolve::RULES.contains(&name)
            {
                selected.push(name.to_string());
            } else {
                return Err(format!("unknown rule {arg}"));
            }
        }
        Ok(Rules(Some(selected)))
    }

    fn has(&self, name: &str) -> bool {
        self.0
            .as_ref()
            .is_none_or(|rules| rules.iter().any(|rule| rule == name))
    }

    fn any(&self, names: &[&str]) -> bool {
        names.iter().any(|name| self.has(name))
    }
}

/// What to check.
pub struct Request {
    pub settings: settings::Settings,
    pub cwd: PathBuf,
    /// Files and directories, as normalized absolute paths.
    pub paths: Vec<PathBuf>,
    /// Patterns of files to leave out.
    pub excluded: Override,
    pub rules: Rules,
    pub rust: resolve::Options,
}

impl Request {
    /// Whether a pattern leaves out this file or, as in `.gitignore`, a directory that it is in.
    fn excludes(&self, file: &Path) -> bool {
        self.excluded.matched(file, false).is_ignore()
            || file
                .ancestors()
                .skip(1)
                .take_while(|dir| *dir != self.cwd && paths::inside(&self.cwd, dir))
                .any(|dir| self.excluded.matched(dir, true).is_ignore())
    }
}

#[derive(Default)]
pub struct Report {
    /// Sorted by file and position.
    pub findings: Vec<Finding>,
    /// Source files and directories that could not be checked, with the reason.
    pub skipped: Vec<(PathBuf, &'static str)>,
    /// The number of source files checked, when the selected rules look at any.
    pub files: Option<usize>,
    pub crates: usize,
}

/// The files that a request leads to, by directory, and the directories that were walked.
struct Selection {
    files: BTreeMap<PathBuf, BTreeSet<Box<str>>>,
    directories: Vec<PathBuf>,
}

impl Selection {
    fn count(&self) -> usize {
        self.files.values().map(BTreeSet::len).sum()
    }
}

fn select(request: &Request, disk: &Disk, roots: &mut Roots, cargo: bool) -> Selection {
    let mut selection = Selection {
        files: BTreeMap::new(),
        directories: Vec::new(),
    };
    let mut walks: Vec<(Root, &PathBuf)> = Vec::new();
    for path in &request.paths {
        match disk.kind(path) {
            Some(Kind::Dir) => {
                walks.push((Root::new(&request.settings, disk, roots.of(path)), path));
                selection.directories.push(path.clone());
            }
            Some(Kind::File) => {
                let name = paths::file_name(path);
                if let Some(dir) = path.parent().filter(|_| has_code_extension(&name)) {
                    selection
                        .files
                        .entry(dir.to_path_buf())
                        .or_default()
                        .insert(name.into());
                }
            }
            _ => {}
        }
    }
    let walked: Vec<Vec<Checked>> = walks
        .par_iter()
        .with_max_len(1)
        .map(|(root, path)| {
            let mut needed: Vec<PathBuf> = root
                .component_roots
                .iter()
                .map(|tree| paths::resolve(&root.dir, tree))
                .collect();
            needed.push(root.packages.clone());
            let walk = Walk {
                disk,
                excluded: &request.excluded,
                needed: &needed,
                root: &root.dir,
                wanted: Some(has_code_extension),
                cargo,
            };
            walk.run(path)
        })
        .collect();
    for Checked { dir, names } in walked.into_iter().flatten() {
        selection.files.entry(dir).or_default().extend(names);
    }
    selection
}

/// The source files that a request would check, sorted.
pub fn list_files(request: &Request) -> Vec<PathBuf> {
    let disk = Disk::default();
    let mut roots = Roots::new(&request.settings, &request.cwd, &disk);
    let mut files: Vec<PathBuf> = select(request, &disk, &mut roots, false)
        .files
        .iter()
        .flat_map(|(dir, names)| names.iter().map(|name| dir.join(&**name)))
        .collect();
    files.sort_unstable();
    files
}

pub fn check(request: &Request) -> Report {
    let disk = Disk::default();
    let sources = request.rules.any(&SOURCE_RULES);
    let workspace = request.rules.any(&[
        "package-manifest",
        "no-unpackaged-files",
        "component-packages",
    ]) || request.rules.any(&graph::RULES)
        || request.rules.any(&modules::RULES);
    let rust = request.rules.any(&resolve::RULES);

    let mut roots = Roots::new(&request.settings, &request.cwd, &disk);
    let selection =
        (sources || workspace).then(|| select(request, &disk, &mut roots, rust || workspace));
    let (mut report, crates) = rayon::join(
        || match &selection {
            Some(selection) => check_files(request, &disk, selection, &mut roots),
            None => Report::default(),
        },
        || rust.then(|| resolve::check(&disk, &request.paths, &request.rust)),
    );
    if let Some(crates) = crates {
        report.findings.extend(crates.findings);
        report.crates = crates.crates;
    }
    report.findings.retain(|finding| {
        let name = finding.rule_id.strip_prefix("flatcap/");
        request.rules.has(name.unwrap_or(&finding.rule_id))
    });
    report.findings.sort_by(|a, b| {
        (&a.file, a.start, &a.rule_id, &a.message).cmp(&(&b.file, b.start, &b.rule_id, &b.message))
    });
    report.findings.dedup_by(|a, b| {
        (&a.file, a.start, &a.rule_id, &a.message) == (&b.file, b.start, &b.rule_id, &b.message)
    });
    let unread = disk.take_unread().into_iter();
    report
        .skipped
        .extend(unread.map(|dir| (dir, "cannot be read")));
    report.skipped.sort();
    report.skipped.dedup();
    report
}

/// The rules over source files, package manifests and the repository's layout.
fn check_files(request: &Request, disk: &Disk, selection: &Selection, roots: &mut Roots) -> Report {
    // One `Root` for each workspace root that a file or directory belongs to.
    let mut indexes: FxHashMap<PathBuf, usize> = FxHashMap::default();
    let mut spaces: Vec<Root> = Vec::new();
    let mut space_of = |dir: &Path| {
        let root = roots.of(dir);
        *indexes.entry(root).or_insert_with_key(|root| {
            spaces.push(Root::new(&request.settings, disk, root.clone()));
            spaces.len() - 1
        })
    };
    let placed: Vec<(usize, &PathBuf)> = selection
        .files
        .keys()
        .map(|dir| (space_of(dir), dir))
        .collect();
    let walked: Vec<(usize, &PathBuf)> = selection
        .directories
        .iter()
        .map(|dir| (space_of(dir), dir))
        .collect();
    let dirs: Vec<Dir> = placed
        .par_iter()
        .map(|&(space, dir)| Dir::new(&spaces[space], dir.clone()))
        .collect();

    let check_sources = || {
        if !request.rules.any(&SOURCE_RULES) {
            return Vec::new();
        }
        let files: Vec<(&Dir, &str)> = dirs
            .iter()
            .zip(selection.files.values())
            .flat_map(|(dir, names)| names.iter().map(move |name| (dir, &**name)))
            .collect();
        // Small pieces: a large one can no longer be shared once a thread has begun it.
        files
            .par_iter()
            .with_max_len(4)
            .map(|(dir, name)| check_source(dir, name))
            .collect()
    };
    let check_workspaces = || {
        spaces
            .par_iter()
            .enumerate()
            .flat_map_iter(|(index, root)| {
                let dirs: Vec<&Dir> = placed
                    .iter()
                    .zip(&dirs)
                    .filter(|((space, _), _)| *space == index)
                    .map(|(_, dir)| dir)
                    .collect();
                let walked: Vec<&PathBuf> = walked
                    .iter()
                    .filter(|(space, _)| *space == index)
                    .map(|(_, dir)| *dir)
                    .collect();
                check_workspace(request, root, &dirs, &walked, &selection.directories)
            })
            .collect()
    };
    let (sources, workspaces): (Vec<Result<Vec<Finding>, _>>, Vec<Finding>) =
        rayon::join(check_sources, check_workspaces);
    let mut report = Report {
        findings: workspaces,
        files: Some(selection.count()),
        ..Report::default()
    };
    for source in sources {
        match source {
            Ok(findings) => report.findings.extend(findings),
            Err(skipped) => report.skipped.push(skipped),
        }
    }
    report
}

/// A finding about a manifest or another file as a whole.
fn finding_about(
    root: &Root,
    file: &str,
    rule: &str,
    message_id: &str,
    message: String,
) -> Finding {
    Finding {
        file: paths::display(&root.dir.join(file)),
        rule_id: format!("flatcap/{rule}"),
        message_id: message_id.to_string(),
        message,
        line: 1,
        column: 1,
        end_line: 1,
        end_column: 1,
        start: 0,
        end: 0,
        fix: None,
    }
}

/// The manifests of one workspace and, when its root is checked, its layout. `dirs` are the directories
/// of checked files in it and `walked` those the request names; `entered` are all that were walked.
fn check_workspace(
    request: &Request,
    root: &Root,
    dirs: &[&Dir],
    walked: &[&PathBuf],
    entered: &[PathBuf],
) -> Vec<Finding> {
    // A file directly in the root, or the root itself, stands for the whole workspace.
    let whole = dirs.iter().any(|dir| dir.at_root()) || walked.iter().any(|dir| **dir == root.dir);
    let packages = || check_packages(request, root, dirs, walked, entered, whole);
    let layout = || {
        let mut out = Vec::new();
        let unpackaged = request.rules.has("no-unpackaged-files");
        let components = request.rules.has("component-packages");
        if !whole || !(unpackaged || components) {
            return out;
        }
        let files = layout::repository_files(root);
        let (stray, groups) = rayon::join(
            || unpackaged.then(|| layout::unpackaged_files(root, &files)),
            || components.then(|| layout::component_group_packages(root, &files)),
        );
        if let Some(stray) = stray {
            out.extend(stray.into_iter().map(|file| {
                finding_about(
                    root,
                    file,
                    "no-unpackaged-files",
                    "unpackagedFile",
                    format!("{file} does not belong to a package: an ancestor directory up to packagesDir needs a package.json."),
                )
            }));
        }
        if let Some(groups) = groups {
            out.extend(groups.into_iter().map(|file| {
                finding_about(
                    root,
                    file,
                    "component-packages",
                    "componentGroupPackage",
                    format!("{file}: a components/ or _components/ folder groups packages and cannot be a package itself; declare component packages in subdirectories."),
                )
            }));
        }
        out
    };
    let (mut findings, layout) = rayon::join(packages, layout);
    findings.extend(layout);
    findings
}

/// Lists packagesDir and reads the manifests in it.
fn walk_packages(root: &Root) {
    let walk = Walk {
        disk: root.disk,
        excluded: &Override::empty(),
        needed: &[],
        root: &root.dir,
        wanted: None,
        cargo: true,
    };
    walk.run(&root.packages);
}

/// The rules over package manifests, dependencies between packages and generated crates.
fn check_packages(
    request: &Request,
    root: &Root,
    dirs: &[&Dir],
    walked: &[&PathBuf],
    entered: &[PathBuf],
    whole: bool,
) -> Vec<Finding> {
    let manifests = request.rules.has("package-manifest");
    let cycles = whole && request.rules.has(graph::CYCLES);
    let public = whole && request.rules.has(graph::PUBLIC);
    let generated = root.settings.shared_crate.is_some()
        && (whole || !walked.is_empty())
        && request.rules.any(&modules::RULES);
    // The packages that own a checked file, and those in the directories to check.
    let mut packages: Vec<Arc<PackageInfo>> = Vec::new();
    if manifests {
        packages.extend(
            dirs.iter()
                .filter(|dir| dir.active())
                .filter_map(|dir| dir.owner.clone()),
        );
        if !whole {
            for dir in walked {
                packages.extend(rust::packages_below(root, dir));
            }
        }
    }
    // A crate is checked against every other one.
    let needs_scan = (whole && manifests)
        || cycles
        || public
        || generated
        || packages
            .iter()
            .any(|info| rust::is_rust_package(root, info));
    let scan: Option<Scan> = needs_scan.then(|| {
        if !entered.iter().any(|dir| paths::inside(dir, &root.packages)) {
            walk_packages(root);
        }
        rust::collect_scan(root)
    });
    let Some(all) = &scan else {
        return check_manifests(request, root, packages, None, whole);
    };
    let ((mut findings, cycles), (public, generated)) = rayon::join(
        || {
            rayon::join(
                || match manifests {
                    true => check_manifests(request, root, packages, scan.as_ref(), whole),
                    false => Vec::new(),
                },
                || match cycles {
                    true => graph::dependency_cycles(root, &all.packages),
                    false => Vec::new(),
                },
            )
        },
        || {
            rayon::join(
                || match public {
                    true => graph::needlessly_public(root, all),
                    false => Vec::new(),
                },
                || match generated {
                    true => modules::check(root, &all.packages, |file| {
                        request.paths.iter().any(|path| paths::inside(path, file))
                            && !request.excludes(file)
                    }),
                    false => Vec::new(),
                },
            )
        },
    );
    findings.extend(cycles);
    findings.extend(public);
    findings.extend(generated);
    findings
}

/// The problems of the packages' manifests. One that a pattern leaves out is not reported, but counts for the others:
/// its name is taken.
fn check_manifests(
    request: &Request,
    root: &Root,
    mut packages: Vec<Arc<PackageInfo>>,
    scan: Option<&Scan>,
    whole: bool,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut names: FxHashMap<&str, usize> = FxHashMap::default();
    if let Some(scan) = scan.filter(|_| whole) {
        packages.extend(scan.packages.iter().cloned());
        for name in scan.packages.iter().filter_map(|info| info.name.as_deref()) {
            *names.entry(name).or_default() += 1;
        }
        if !scan.problems.is_empty() {
            findings.push(finding_about(
                root,
                "Cargo.toml",
                "package-manifest",
                "invalidManifest",
                format!("Cargo.toml: {}.", scan.problems.join("; ")),
            ));
        }
    }
    let mut seen: FxHashSet<PathBuf> = FxHashSet::default();
    packages.retain(|info| {
        seen.insert(info.dir.clone()) && !request.excludes(&info.dir.join("package.json"))
    });
    let problems: Vec<Finding> = packages
        .par_iter()
        .filter_map(|info| {
            let mut problems = manifest::manifest_problems(root, info);
            if let Some(scan) = scan {
                problems.extend(rust::rust_package_problems(
                    root,
                    info,
                    &scan.crate_catalog,
                    &scan.root_catalog,
                ));
            }
            if let Some(name) = info.name.as_deref() {
                if names.get(name).is_some_and(|count| *count > 1) {
                    problems.push(format!("duplicate workspace name {name}"));
                }
            }
            if problems.is_empty() {
                return None;
            }
            let manifest = root.relative(&info.dir.join("package.json"));
            let message = format!("{manifest}: {}.", problems.join("; "));
            Some(finding_about(
                root,
                &manifest,
                "package-manifest",
                "invalidManifest",
                message,
            ))
        })
        .collect();
    findings.extend(problems);
    findings
}

thread_local! {
    /// The arena that syntax trees are parsed into, emptied after each file.
    static ARENA: RefCell<Allocator> = RefCell::new(Allocator::default());
}

type Skipped = (PathBuf, &'static str);

fn check_source(dir: &Dir, name: &str) -> Result<Vec<Finding>, Skipped> {
    let path = dir.path.join(name);
    read_text(&path, |text| {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        ARENA.with_borrow_mut(|arena| {
            arena.reset();
            let facts = facts::parse(arena, &path, text)?;
            let source = rules::Source {
                dir,
                name,
                path: &path,
                text,
            };
            Some(source_findings(&source, &facts))
        })
    })
    .ok_or("cannot be read as UTF-8 text")
    .and_then(|findings| findings.ok_or("does not parse"))
    .map_err(|reason| (path, reason))
}

fn source_findings(source: &rules::Source, facts: &facts::Facts) -> Vec<Finding> {
    let mut diagnostics = rules::check_source(source, facts);
    if !facts.suppressions.is_empty() {
        diagnostics.retain(|d| {
            !facts
                .suppressions
                .covers(&format!("flatcap/{}", d.rule), d.start)
        });
    }
    if diagnostics.is_empty() {
        return Vec::new();
    }
    let index = LineIndex::new(source.text);
    diagnostics
        .into_iter()
        .map(|d| {
            let (line, column) = index.position(source.text, d.start as usize);
            let (end_line, end_column) = index.position(source.text, d.end as usize);
            Finding {
                file: paths::display(source.path),
                rule_id: format!("flatcap/{}", d.rule),
                message_id: d.message_id.to_string(),
                message: d.message,
                line,
                column,
                end_line,
                end_column,
                start: d.start,
                end: d.end,
                fix: None,
            }
        })
        .collect()
}
