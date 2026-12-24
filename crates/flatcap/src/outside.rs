//! Rust code that is not part of the generated crate's library but uses it: the binaries, tests and build scripts
//! of packages, and the crates outside packagesDir, such as the ones that apps ship. A package is a module of the
//! crate there, not a crate of its own, and such a crate lists the packages it uses as features.

use crate::crates::{cargo_table, code_start, Plan};
use crate::disk::{Disk, Kind};
use crate::fix::Fix;
use crate::generated::has_generated_notice;
use crate::modules::{colons, findings_in, ident, leaves, package_path, punct, Found, PACKAGES};
use crate::paths::*;
use crate::resolve::module_files;
use crate::resolve_cargo::expand_member;
use crate::switches::APPS;
use crate::workspace::Root;
use crate::{finding_about, Finding};
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

/// What `crate::` means in a file, and how it names a package.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    /// The root file of a target is its own: `crate::` is right.
    Target,
    /// A module of the generated test target.
    Test,
    /// A module of the generated build script, which has the packages it uses as modules too.
    BuildScript,
    /// A crate outside packagesDir.
    App,
}

/// A file outside the library.
struct Outside {
    role: Role,
    /// The package it belongs to.
    package: Option<usize>,
    /// How many modules below the target's entry file it is, if there is one answer.
    depth: Option<usize>,
}

/// What a file says about the crate and its packages.
#[derive(Default)]
struct Uses {
    /// Each module of the crate that it names.
    modules: Vec<(String, Range<usize>)>,
    /// Whether it does something with the crate that hides which modules it uses.
    opaque: bool,
    /// Each package it names as a crate of its own.
    crates: Vec<Named>,
    /// Each `crate::`, with how many inline modules it is in.
    roots: Vec<(Range<usize>, usize, bool)>,
}

struct Named {
    name: String,
    /// From a `::` before it.
    span: Range<usize>,
    depth: usize,
    /// Whether a `use` imports the package under its own name.
    whole: bool,
    /// Not in a `macro_rules!`.
    certain: bool,
}

struct Reader<'a> {
    /// What Rust code calls the crate.
    lib: &'a str,
    /// The packages, by the names their crates would have.
    packages: &'a HashMap<&'a str, usize>,
    uses: Uses,
}

impl Reader<'_> {
    /// `inside` says that a path before these tokens continues in them, as in `a::{…}`.
    fn read(&mut self, tokens: TokenStream, depth: usize, inside: bool, certain: bool) {
        let trees: Vec<TokenTree> = tokens.into_iter().collect();
        for (at, tree) in trees.iter().enumerate() {
            match tree {
                TokenTree::Group(group) => {
                    let word = |back: usize| ident(trees.get(at.checked_sub(back)?));
                    let after_path = at >= 2 && colons(&trees, at - 2);
                    let module =
                        group.delimiter() == Delimiter::Brace && word(2).as_deref() == Some("mod");
                    let definition = word(3).as_deref() == Some("macro_rules");
                    self.read(
                        group.stream(),
                        depth + usize::from(module),
                        after_path && group.delimiter() == Delimiter::Brace,
                        certain && !definition,
                    );
                }
                TokenTree::Literal(literal) => self.text(&literal.to_string()),
                TokenTree::Ident(_) => self.name(&trees, at, depth, inside, certain),
                TokenTree::Punct(_) => {}
            }
        }
    }

    /// Attributes can hold a path as text, as in `#[serde(with = "demo::codec")]`.
    fn text(&mut self, literal: &str) {
        let start = format!("{}::", self.lib);
        for (at, _) in literal.match_indices(&start) {
            let rest = &literal[at + start.len()..];
            let end = rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '_');
            let name = &rest[..end.unwrap_or(rest.len())];
            self.uses.modules.push((name.to_string(), 0..0));
        }
    }

    fn name(&mut self, trees: &[TokenTree], at: usize, depth: usize, inside: bool, certain: bool) {
        let name = ident(trees.get(at)).unwrap_or_default();
        let span = trees[at].span().byte_range();
        let mut start = span.start;
        if at >= 2 && colons(trees, at - 2) {
            // After a name or a `>`, the `::` continues a path.
            if at >= 3 && (ident(trees.get(at - 3)).is_some() || punct(trees.get(at - 3), '>')) {
                return;
            }
            start = trees[at - 2].span().byte_range().start;
        } else if inside && (at == 0 || punct(trees.get(at - 1), ',')) {
            return;
        }
        let back = |back: usize| at.checked_sub(back).and_then(|at| trees.get(at));
        if punct(back(1), '.') || punct(back(1), '$') {
            return;
        }
        let path = colons(trees, at + 1);
        if name == "crate" && path {
            self.uses.roots.push((span, depth, certain));
            return;
        }
        // `use name;`, `use name as other;` and `extern crate name;`.
        let import = matches!(ident(back(1)).as_deref(), Some("use" | "crate"));
        let renamed = ident(trees.get(at + 1)).as_deref() == Some("as");
        if name == self.lib {
            if path {
                self.modules(trees, at + 3);
            } else if import || renamed {
                self.uses.opaque = true;
            }
        } else if self.packages.contains_key(name.as_str()) && (path || import) {
            self.uses.crates.push(Named {
                name,
                span: start..span.end,
                depth,
                whole: import && !path && !renamed,
                certain,
            });
        }
    }

    /// The modules that follow `demo::`.
    fn modules(&mut self, trees: &[TokenTree], at: usize) {
        match trees.get(at) {
            Some(TokenTree::Ident(name)) => {
                let span = name.span().byte_range();
                self.uses.modules.push((name.to_string(), span));
            }
            Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Brace => {
                let inner: Vec<TokenTree> = group.stream().into_iter().collect();
                for leaf in leaves(&inner) {
                    self.modules(&inner, leaf);
                }
            }
            _ => self.uses.opaque = true,
        }
    }
}

/// The findings in the files that `wanted` accepts. `library` holds the files that the library compiles.
pub fn check(
    root: &Root,
    plan: &Plan,
    library: &HashSet<PathBuf>,
    wanted: impl Fn(&Path) -> bool + Sync,
) -> Vec<Finding> {
    let packages: HashMap<&str, usize> = plan
        .packages
        .iter()
        .enumerate()
        .map(|(index, package)| (package.lib_name.as_str(), index))
        .collect();
    let mut files: HashMap<PathBuf, Outside> = HashMap::new();
    let targets: Vec<(usize, Role, Vec<(PathBuf, usize)>, bool)> = plan
        .packages
        .par_iter()
        .enumerate()
        .flat_map_iter(|(index, package)| {
            let joined = package.joined_tests();
            package.target_files().into_iter().map(move |target| {
                let role = if package.build_script.as_ref() == Some(&target) {
                    Role::BuildScript
                } else if joined.contains(&target) {
                    Role::Test
                } else {
                    Role::Target
                };
                let (files, sure) = module_files(root.disk, &target);
                (index, role, files, sure)
            })
        })
        .collect();
    for (index, role, found, sure) in targets {
        for (file, depth) in found {
            if library.contains(&file) {
                continue;
            }
            files
                .entry(file)
                .and_modify(|known| {
                    if known.role != role || known.depth != Some(depth) {
                        known.depth = None;
                    }
                    if known.package != Some(index) {
                        known.package = None;
                    }
                })
                .or_insert(Outside {
                    role,
                    package: Some(index),
                    depth: sure.then_some(depth),
                });
        }
    }
    let mut findings: Vec<Finding> = files
        .par_iter()
        .filter(|(file, _)| wanted(file))
        .flat_map_iter(|(file, place)| check_file(plan, &packages, file, place).0)
        .collect();
    let apps: Vec<App> = apps(root, plan);
    findings.par_extend(
        apps.par_iter()
            .flat_map_iter(|app| check_app(root, plan, &packages, app, &wanted)),
    );
    findings
}

fn check_file(
    plan: &Plan,
    packages: &HashMap<&str, usize>,
    file: &Path,
    place: &Outside,
) -> (Vec<Finding>, Uses) {
    let nothing = || (Vec::new(), Uses::default());
    let Ok(text) = std::fs::read_to_string(file) else {
        return nothing();
    };
    let start = code_start(&text);
    // A file that does not parse is rustc's to report.
    let Ok(tokens) = text[start..].parse::<TokenStream>() else {
        return nothing();
    };
    let mut reader = Reader {
        lib: &plan.lib_name,
        packages,
        uses: Uses::default(),
    };
    reader.read(tokens, 0, false, !has_generated_notice(&text));
    let uses = reader.uses;
    let lib = &plan.lib_name;
    let mut found = Vec::new();
    if matches!(place.role, Role::Test | Role::BuildScript) {
        let whose = match place.role {
            Role::Test => "the test target that the packages share",
            _ => "the build script that flatcap generates",
        };
        for (span, depth, certain) in &uses.roots {
            let fix = place.depth.filter(|_| *certain);
            found.push(Found {
                message_id: "cratePath",
                message: format!(
                    "crate is {whose}, which has this file as a module: use self or super."
                ),
                span: span.clone(),
                fix: fix.map(|at| (span.clone(), package_path(at + depth))),
            });
        }
    }
    for named in &uses.crates {
        let package = &plan.packages[packages[named.name.as_str()]];
        let new = match (place.role, place.depth) {
            // The build script's own module is one below the packages it uses.
            (Role::BuildScript, Some(at)) => Some(format!(
                "{}::{}",
                package_path(at + named.depth + 1),
                package.module
            )),
            (Role::BuildScript, None) => None,
            _ => Some(format!("{lib}::{}", package.module)),
        };
        let shown = match &new {
            Some(new) => new.clone(),
            None => format!("super::{}", package.module),
        };
        let renamed = match named.whole && package.module != package.lib_name {
            true => format!(" as {}", package.lib_name),
            false => String::new(),
        };
        found.push(Found {
            message_id: "cratePackage",
            message: format!("{} is a module, not a crate: write {shown}.", named.name),
            span: named.span.clone(),
            fix: new
                .filter(|_| named.certain)
                .map(|new| (named.span.clone(), format!("{new}{renamed}"))),
        });
    }
    if let Some(index) = place.package.filter(|_| place.role != Role::BuildScript) {
        let own = &plan.packages[index];
        let declared = plan.declared(index);
        let by_module: HashMap<&str, &str> = plan
            .packages
            .iter()
            .map(|package| (package.module.as_str(), package.lib_name.as_str()))
            .collect();
        for (module, span) in &uses.modules {
            let Some(name) = by_module.get(module.as_str()) else {
                continue;
            };
            if *module != own.module && !declared.contains(name) {
                found.push(Found {
                    message_id: "undeclaredPackage",
                    message: format!("{name} is not in the cargo.dependencies of this package."),
                    span: span.clone(),
                    fix: None,
                });
            }
        }
    }
    found.sort_by_key(|found| (found.span.start, found.message_id));
    (findings_in(file, &text, start, found), uses)
}

/// A crate outside packagesDir that uses packages.
struct App {
    dir: PathBuf,
    manifest: toml::Table,
    /// Each entry about the crate for apps: the names of the tables it is in, whether that is for tests only, and
    /// its features.
    entries: Vec<(Vec<String>, bool, Vec<String>)>,
    /// An entry about the crate that holds the packages.
    whole: Option<Vec<String>>,
}

/// The hand-written crates that use packages: members of the workspace, and those it excludes because they are
/// workspaces of their own.
fn apps(root: &Root, plan: &Plan) -> Vec<App> {
    let Some(workspace) = cargo_table(root.disk, &root.dir) else {
        return Vec::new();
    };
    let workspace = workspace.get("workspace");
    let shared = workspace.and_then(|w| w.get("dependencies")?.as_table());
    let for_apps = plan.folder.join(APPS);
    let dirs: BTreeSet<PathBuf> = ["members", "exclude"]
        .into_iter()
        .filter_map(|key| workspace?.get(key)?.as_array())
        .flatten()
        .filter_map(toml::Value::as_str)
        .flat_map(|pattern| expand_member(root.disk, &root.dir, pattern))
        .filter(|dir| *dir != plan.folder)
        .collect();
    let mut out = Vec::new();
    for dir in dirs {
        let Some(manifest) = cargo_table(root.disk, &dir) else {
            continue;
        };
        let mut entries = Vec::new();
        let mut whole = None;
        for (names, table) in dependency_tables(&manifest) {
            for (key, spec) in table {
                let inherited = spec.get("workspace").and_then(toml::Value::as_bool) == Some(true);
                let (source, base) = match shared.and_then(|s| s.get(key)).filter(|_| inherited) {
                    Some(source) => (source, &root.dir),
                    None => (spec, &dir),
                };
                let path = source.get("path").and_then(toml::Value::as_str);
                let path = path.map(|path| resolve(base, path));
                let dev = names.last().is_some_and(|name| name == "dev-dependencies");
                let names = names.iter().cloned().chain([key.clone()]).collect();
                if path.as_ref() == Some(&for_apps) {
                    entries.push((names, dev, features(spec)));
                } else if path.as_ref() == Some(&plan.folder) {
                    whole = Some(names);
                }
            }
        }
        if whole.is_some() || !entries.is_empty() {
            out.push(App {
                dir,
                manifest,
                entries,
                whole,
            });
        }
    }
    out
}

fn features(spec: &toml::Value) -> Vec<String> {
    let list = spec.get("features").and_then(toml::Value::as_array);
    let names = list.into_iter().flatten().filter_map(toml::Value::as_str);
    names.map(str::to_owned).collect()
}

/// Every dependency table of a Cargo.toml, with the names that lead to it.
fn dependency_tables(manifest: &toml::Table) -> Vec<(Vec<String>, &toml::Table)> {
    let mut tables: Vec<(Vec<String>, &toml::Table)> = vec![(Vec::new(), manifest)];
    let targets = manifest.get("target").and_then(toml::Value::as_table);
    tables.extend(targets.into_iter().flatten().filter_map(|(name, table)| {
        Some((vec!["target".to_string(), name.clone()], table.as_table()?))
    }));
    let mut out = Vec::new();
    for (names, table) in tables {
        for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
            if let Some(found) = table.get(key).and_then(toml::Value::as_table) {
                out.push((
                    names.iter().cloned().chain([key.to_string()]).collect(),
                    found,
                ));
            }
        }
    }
    out
}

/// The Rust files of a crate outside packagesDir, and whether only its tests can use each.
fn app_files(disk: &Disk, dir: &Path) -> Vec<(PathBuf, bool)> {
    fn visit(disk: &Disk, dir: &Path, tests: bool, out: &mut Vec<(PathBuf, bool)>) {
        for entry in disk.list(dir).iter() {
            let name = &*entry.name;
            let path = dir.join(name);
            if entry.kind == Kind::Dir {
                let skipped = name.starts_with('.')
                    || matches!(name, "node_modules" | "target")
                    || disk.has(&path, "Cargo.toml");
                if !skipped {
                    let inner = matches!(name, "__tests__" | "tests" | "benches" | "examples");
                    visit(disk, &path, tests || inner, out);
                }
            } else if name.ends_with(".rs") {
                out.push((path, tests));
            }
        }
    }
    let mut out = Vec::new();
    visit(disk, dir, false, &mut out);
    out
}

fn check_app(
    root: &Root,
    plan: &Plan,
    packages: &HashMap<&str, usize>,
    app: &App,
    wanted: &(impl Fn(&Path) -> bool + Sync),
) -> Vec<Finding> {
    let place = Outside {
        role: Role::App,
        package: None,
        depth: None,
    };
    let modules: HashSet<&str> = plan.packages.iter().map(|p| p.module.as_str()).collect();
    let mut findings = Vec::new();
    // Each package it uses, and whether only its tests do.
    let mut used: BTreeMap<String, bool> = BTreeMap::new();
    let mut opaque = false;
    for (file, tests) in app_files(root.disk, &app.dir) {
        let (found, uses) = check_file(plan, packages, &file, &place);
        opaque |= uses.opaque;
        if wanted(&file) {
            findings.extend(found);
        }
        let named = uses.crates.iter().map(|named| {
            let package = packages[named.name.as_str()];
            plan.packages[package].module.clone()
        });
        let direct = uses.modules.into_iter().map(|(module, _)| module);
        for module in direct.chain(named).filter(|m| modules.contains(m.as_str())) {
            *used.entry(module).or_insert(true) &= tests;
        }
    }
    let file = app.dir.join("Cargo.toml");
    if !wanted(&file) {
        return findings;
    }
    let shown = root.relative(&file);
    if let Some(names) = &app.whole {
        let message = format!(
            "{shown}: {} takes the packages of every platform. Depend on {} instead, with the packages the code uses as features.",
            names.join("."),
            root.relative(&plan.folder.join(APPS)),
        );
        findings.push(finding_about(root, &shown, PACKAGES, "wholeCrate", message));
        return findings;
    }
    let listed = |tests: bool| -> HashSet<&str> {
        let entries = app.entries.iter().filter(|(_, dev, _)| tests || !*dev);
        let features = entries.flat_map(|(_, _, features)| features);
        features.map(String::as_str).collect()
    };
    let (normal, any) = (listed(false), listed(true));
    let has_tests_entry = app.entries.iter().any(|(_, dev, _)| *dev);
    let mut done = HashSet::new();
    for (names, dev, features) in &app.entries {
        // One entry of each kind gets what is missing.
        let missing: Vec<&str> = used
            .iter()
            .filter(|(module, tests)| match **tests {
                true if has_tests_entry => *dev && !any.contains(module.as_str()),
                true => !any.contains(module.as_str()),
                false => !*dev && !normal.contains(module.as_str()),
            })
            .map(|(module, _)| module.as_str())
            .filter(|module| done.insert(module.to_string()))
            .collect();
        let entry = names.join(".");
        if !missing.is_empty() {
            let mut list = features.clone();
            list.extend(missing.iter().map(|name| name.to_string()));
            let message = format!(
                "{shown}: the features of {entry} must list the packages the code uses: add {}.",
                missing.join(", ")
            );
            findings.push(Finding {
                fix: list_fix(&file, &app.manifest, names, &list),
                ..finding_about(root, &shown, PACKAGES, "unlistedPackage", message)
            });
        }
        let unused: Vec<&str> = features
            .iter()
            .map(String::as_str)
            .filter(|name| modules.contains(name) && !used.contains_key(*name))
            .collect();
        if !unused.is_empty() && !opaque {
            let message = format!(
                "{shown}: the features of {entry} list packages that the code does not use: remove {}. To keep one for what it does on its own, write use {}::{} as _;",
                unused.join(", "),
                plan.lib_name,
                unused[0],
            );
            findings.push(finding_about(
                root,
                &shown,
                PACKAGES,
                "unusedPackage",
                message,
            ));
        }
    }
    findings
}

/// The edit that gives a dependency this list of features: the one `features = […]` whose replacement changes
/// that and nothing else.
fn list_fix(file: &Path, manifest: &toml::Table, names: &[String], list: &[String]) -> Option<Fix> {
    let text = std::fs::read_to_string(file).ok()?;
    let mut expected = toml::Value::Table(manifest.clone());
    let mut entry = &mut expected;
    for name in names {
        entry = entry.get_mut(name)?;
    }
    let wanted = list.iter().cloned().map(toml::Value::String).collect();
    let table = entry.as_table_mut()?;
    table.insert("features".to_string(), toml::Value::Array(wanted));
    let toml::Value::Table(expected) = expected else {
        return None;
    };
    let quoted: Vec<String> = list.iter().map(|name| format!("\"{name}\"")).collect();
    let new = format!("[{}]", quoted.join(", "));
    text.match_indices("features").find_map(|(at, word)| {
        let rest = &text[at + word.len()..];
        let open = at + word.len() + rest.find('[')?;
        let between = text[at + word.len()..open].trim();
        let close = open + text[open..].find(']')? + 1;
        let changed = format!("{}{new}{}", &text[..open], &text[close..]);
        (between == "=" && changed.parse::<toml::Table>().ok()? == expected).then(|| Fix {
            file: file.to_path_buf(),
            span: open..close,
            old: text[open..close].to_string(),
            new: new.clone(),
        })
    })
}
