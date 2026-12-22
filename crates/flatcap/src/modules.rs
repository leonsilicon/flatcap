//! The checks of a workspace whose Cargo manifests flatcap generates: `rust-packages`, about package.json
//! and the generated files, and `movable-rust-packages`, about Rust code that would stop compiling when
//! flatcap puts its package in another crate.
//!
//! Which packages share a crate can change with any dependency in the workspace, so the rule goes by what a
//! package's own code says, and not by the crate it is in now.

use crate::crates::{code_start, plan, read_entry_file, Plan, RustPackage, WIRING_FILE};
use crate::disk::{Disk, Kind, PackageInfo};
use crate::fix::Fix;
use crate::generated::has_generated_notice;
use crate::paths::*;
use crate::resolve::module_files;
use crate::workspace::Root;
use crate::{finding_about, Finding, LineIndex};
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use rayon::prelude::*;
use regex::Regex;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use syn::spanned::Spanned;
use syn::visit::Visit;

pub const PACKAGES: &str = "rust-packages";
pub const MOVABLE: &str = "movable-rust-packages";
pub const RULES: [&str; 2] = [MOVABLE, PACKAGES];

/// Traits every file can name without an import.
const PRELUDE_TRAITS: [&str; 25] = [
    "AsMut",
    "AsRef",
    "Clone",
    "Copy",
    "Default",
    "DoubleEndedIterator",
    "Drop",
    "Eq",
    "ExactSizeIterator",
    "Extend",
    "Fn",
    "FnMut",
    "FnOnce",
    "From",
    "FromIterator",
    "Into",
    "IntoIterator",
    "Iterator",
    "Ord",
    "PartialEq",
    "PartialOrd",
    "ToOwned",
    "ToString",
    "TryFrom",
    "TryInto",
];

/// The findings of both rules in the files that `wanted` accepts, or none without `cratesDir`.
pub fn check(
    root: &Root,
    packages: &[Arc<PackageInfo>],
    wanted: impl Fn(&Path) -> bool + Sync,
) -> Vec<Finding> {
    let Some(plan) = plan(root, packages) else {
        return Vec::new();
    };
    let mut findings: Vec<Finding> = plan
        .problems
        .iter()
        .map(|problem| {
            let manifest = root.relative(&problem.dir.join("package.json"));
            let message = format!("{manifest}: {}.", problem.message);
            Finding {
                fix: problem.fix.clone().filter(|fix| wanted(&fix.file)),
                ..finding_about(root, &manifest, PACKAGES, "invalidRustPackage", message)
            }
        })
        .collect();
    let stale = plan.stale();
    if let Some(first) = stale.first().filter(|_| plan.problems.is_empty()) {
        let message = format!(
            "package.json: {} generated Rust files are missing or out of date, such as {}: run flatcap generate.",
            stale.len(),
            root.relative(first)
        );
        findings.push(finding_about(
            root,
            "package.json",
            PACKAGES,
            "staleRustPackages",
            message,
        ));
    }
    findings.retain(|finding| wanted(Path::new(&finding.file)));
    let places = module_files_of(root, &plan);
    let sources: Vec<(usize, &PathBuf, &Place)> = places
        .iter()
        .filter_map(|(file, place)| Some((place.package?, file, place)))
        // A crate of its own with only a library must still not count on the crates of others.
        .filter(|(index, file, _)| {
            let package = &plan.packages[*index];
            (package.alone.is_none() || !package.has_other_targets()) && wanted(file)
        })
        .collect();
    findings.par_extend(sources.par_iter().with_max_len(4).flat_map_iter(
        |(index, file, place)| check_source(&plan, *index, file, place.known, place.depth),
    ));
    let checked: HashSet<&PathBuf> = sources.iter().map(|(_, file, _)| *file).collect();
    // Every generated crate is as far from the root as this one.
    let crates_dir = resolve(&root.dir, root.settings.crates_dir.as_deref().unwrap_or(""));
    let any_crate = crates_dir.join("crate");
    let from_crate = |path: &Path| format!("/{}", relative(&any_crate, path));
    let packages = from_crate(&root.packages);
    let every: Vec<(&PathBuf, &Place)> = places.iter().filter(|(file, _)| wanted(file)).collect();
    findings.par_extend(
        every
            .into_par_iter()
            .with_max_len(16)
            .flat_map_iter(|(file, place)| {
                let movable = |index: usize| plan.packages[index].alone.is_none();
                let folder = place
                    .compiled_by
                    .map(|index| from_crate(&plan.packages[index].info.dir));
                crate_variables(
                    file,
                    Variables {
                        any_crate: &any_crate,
                        movable: place.package.is_some_and(movable),
                        packages: &packages,
                        folder: folder.as_deref(),
                        found: Vec::new(),
                    },
                )
            }),
    );
    let scripts: HashSet<PathBuf> = plan
        .packages
        .par_iter()
        .filter_map(|package| package.build_script.as_ref())
        .flat_map_iter(|script| module_files(root.disk, script).0)
        .map(|(file, _)| file)
        // One that the library compiles too is reported as part of that.
        .filter(|file| !checked.contains(file) && wanted(file))
        .collect();
    findings.par_extend(
        scripts
            .par_iter()
            .flat_map_iter(|file| build_script_paths(file)),
    );
    findings
}

/// Where a Rust file is among the modules of the workspace.
struct Place {
    /// The package whose library it is part of.
    package: Option<usize>,
    /// The package that compiles it, in its library or another target, if there is exactly one.
    compiled_by: Option<usize>,
    /// How many modules below its package it is. The best guess, and what is certain: nothing where that has
    /// more than one answer, or another target than one library compiles the file too.
    depth: usize,
    known: Option<usize>,
}

/// Every Rust file that a package compiles, and those in its folder that nothing includes.
fn module_files_of(root: &Root, plan: &Plan) -> HashMap<PathBuf, Place> {
    type Tree = (usize, Option<usize>, Vec<(PathBuf, Option<usize>, usize)>);
    let trees: Vec<Tree> = (0..plan.packages.len())
        .into_par_iter()
        .flat_map_iter(|index| {
            let package = &plan.packages[index];
            let library = package.entry.iter().map(move |entry| {
                let (files, sure) = module_files(root.disk, entry);
                let place = |(file, depth)| (file, Some(depth).filter(|_| sure), depth);
                (index, Some(index), files.into_iter().map(place).collect())
            });
            let targets = package.target_files().into_iter().map(move |target| {
                let (files, _) = module_files(root.disk, &target);
                let place = |(file, depth)| (file, None, depth);
                (index, None, files.into_iter().map(place).collect())
            });
            library.chain(targets).collect::<Vec<Tree>>()
        })
        .collect();
    let mut places: HashMap<PathBuf, Place> = HashMap::new();
    for (compiler, package, files) in trees {
        for (file, known, depth) in files {
            // The package whose folder it is in comes first.
            let own = package.is_some_and(|at| inside(&plan.packages[at].info.dir, &file));
            let place = Place {
                package,
                compiled_by: Some(compiler),
                depth,
                known,
            };
            match places.entry(file) {
                Entry::Vacant(entry) => {
                    entry.insert(place);
                }
                Entry::Occupied(mut entry) => {
                    let first = entry.get_mut();
                    first.compiled_by = first.compiled_by.filter(|other| *other == compiler);
                    // Two packages list different things, so what is right in one can be wrong in the other.
                    if first.known != known || first.package != package {
                        first.known = None;
                    }
                    if package.is_some() && (own || first.package.is_none()) {
                        first.package = package;
                        first.depth = depth;
                    }
                }
            }
        }
    }
    let folders: Vec<(usize, PathBuf, usize)> = (0..plan.packages.len())
        .into_par_iter()
        .flat_map_iter(|index| {
            rust_files(root.disk, &plan.packages[index])
                .into_iter()
                .map(move |(file, depth)| (index, file, depth))
        })
        .collect();
    for (index, file, depth) in folders {
        let place = places.entry(file).or_insert(Place {
            package: None,
            compiled_by: None,
            depth,
            known: None,
        });
        // Nothing but the test or binary of some package includes it, if anything does.
        if place.package.is_none() {
            place.package = Some(index);
            place.depth = depth;
        }
    }
    places.retain(|file, _| inside(&root.packages, file));
    places
}

/// `crate::` in the files of a build script, which is a module of the one flatcap generates.
fn build_script_paths(file: &Path) -> Vec<Finding> {
    fn scan(tokens: TokenStream, found: &mut Vec<Found>) {
        let trees: Vec<TokenTree> = tokens.into_iter().collect();
        for (at, tree) in trees.iter().enumerate() {
            match tree {
                TokenTree::Group(group) => scan(group.stream(), found),
                TokenTree::Ident(name)
                    if name == "crate"
                        && punct(trees.get(at + 1), ':')
                        && !at
                            .checked_sub(1)
                            .is_some_and(|at| punct(trees.get(at), '$')) =>
                {
                    found.push(Found {
                        message_id: "cratePath",
                        message: "crate is the build script that flatcap generates, which has this one as a module: use self or super.".to_string(),
                        span: name.span().byte_range(),
                        fix: None,
                    });
                }
                _ => {}
            }
        }
    }
    let Ok(text) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    if !text.contains("crate") {
        return Vec::new();
    }
    let start = code_start(&text);
    let mut found = Vec::new();
    if let Ok(tokens) = text[start..].parse() {
        scan(tokens, &mut found);
    }
    findings_in(file, &text, start, found)
}

/// What a file is compiled with that depends on its crate.
struct Variables<'a> {
    /// A folder where a generated crate could be.
    any_crate: &'a Path,
    /// Whether the package can share a crate, so that the crate's name is not the package's.
    movable: bool,
    /// The paths of packagesDir and of the package that compiles this file, from any generated crate. There is
    /// none of the latter if several packages do.
    packages: &'a str,
    folder: Option<&'a str>,
    found: Vec<Found>,
}

fn crate_variables(file: &Path, mut variables: Variables) -> Vec<Finding> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    if !text.contains("\"CARGO_") {
        return Vec::new();
    }
    let start = code_start(&text);
    if let Ok(tokens) = text[start..].parse() {
        let certain = !has_generated_notice(&text);
        variables.scan(tokens, false, certain);
    }
    findings_in(file, &text, start, variables.found)
}

impl Variables<'_> {
    /// `joined` says that these are the arguments of a `concat!`.
    fn scan(&mut self, tokens: TokenStream, joined: bool, certain: bool) {
        let trees: Vec<TokenTree> = tokens.into_iter().collect();
        for (at, tree) in trees.iter().enumerate() {
            let TokenTree::Group(group) = tree else {
                continue;
            };
            let before = |back: usize| trees.get(at.checked_sub(back)?);
            let named = |back: usize, name: &str| {
                ident(before(back)).as_deref() == Some(name) && punct(before(back - 1), '!')
            };
            match env_variable(&trees, at, group) {
                Some((variable, span)) => {
                    // Where `env!` starts, and the text that follows in a `concat!`.
                    let start = before(2).map_or(span.start, |t| t.span().byte_range().start);
                    let whole = start..group.span().byte_range().end;
                    let next = match trees.get(at + 2) {
                        Some(TokenTree::Literal(next)) if joined => Some(next),
                        _ => None,
                    };
                    self.variable(&variable, span, whole, next, certain && named(2, "env"));
                }
                None => {
                    // A macro can be used in other packages.
                    let certain = certain && !named(3, "macro_rules");
                    self.scan(group.stream(), named(2, "concat"), certain);
                }
            }
        }
    }

    fn variable(
        &mut self,
        variable: &str,
        span: Range<usize>,
        whole: Range<usize>,
        next: Option<&proc_macro2::Literal>,
        certain: bool,
    ) {
        if !variable.starts_with("CARGO_MANIFEST_") {
            if self.movable {
                self.found.push(Found {
                    message_id: "crateVariable",
                    message: format!("{variable} describes the crate this package happens to be in, not the package."),
                    span,
                    fix: None,
                });
            }
            return;
        }
        let text = next.map(|next| next.to_string()).unwrap_or_default();
        let after_quote = text.strip_prefix('"').unwrap_or_default();
        let is_in = |folder: &str| {
            let rest = after_quote.strip_prefix(folder);
            rest.is_some_and(|rest| rest.starts_with(['/', '"']))
        };
        if variable == "CARGO_MANIFEST_DIR" && is_in(self.packages) {
            let path = after_quote.trim_end_matches('"').trim_start_matches('/');
            let path = resolve(self.any_crate, path);
            // A test can write the file it names. A package that moved has left no folder behind.
            let written = path.extension().is_some() && path.parent().is_some_and(Path::exists);
            let there = written || path.exists();
            if !there && !self.folder.is_some_and(is_in) {
                self.found.push(Found {
                    message_id: "crateVariable",
                    message: format!("there is no {}: write where that is now.", display(&path)),
                    span,
                    fix: None,
                });
            }
            return;
        }
        let folder = self.folder.unwrap_or(self.packages);
        let fix = self.folder.map(|folder| match next {
            Some(next) if after_quote.starts_with('/') => {
                let quote = next.span().byte_range().start + 1;
                (quote..quote, folder.to_string())
            }
            _ => (
                whole,
                format!("concat!(env!(\"CARGO_MANIFEST_DIR\"), \"{folder}\")"),
            ),
        });
        self.found.push(Found {
            message_id: "crateVariable",
            message: format!("{variable} is about the generated Cargo.toml. The folder of this package is concat!(env!(\"CARGO_MANIFEST_DIR\"), \"{folder}{}\").", if self.folder.is_some() { "" } else { "/…" }),
            span,
            fix: fix.filter(|_| certain && variable == "CARGO_MANIFEST_DIR"),
        });
    }
}

/// The files that `#[path = "…"]` attributes of a source file name, such as its unit tests in `__tests__/`.
fn included_files(disk: &Disk, file: &Path) -> Vec<PathBuf> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let attribute = RE.get_or_init(|| Regex::new(r#"#\[path\s*=\s*"([^"]+\.rs)"\s*\]"#).unwrap());
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let dir = file.parent().unwrap_or(file);
    attribute
        .captures_iter(&text)
        .map(|found| resolve(dir, &found[1]))
        .filter(|path| disk.is_file(path) && file_name(path) != WIRING_FILE)
        .collect()
}

/// A package's own Rust files, each with how many modules deep its folder puts it: the entry file is at 0.
pub fn rust_files(disk: &Disk, package: &RustPackage) -> Vec<(PathBuf, usize)> {
    fn visit(
        disk: &Disk,
        dir: &Path,
        depth: usize,
        entry_file: &Path,
        out: &mut Vec<(PathBuf, usize)>,
    ) {
        for entry in disk.list(dir).iter() {
            let name = &*entry.name;
            let path = dir.join(name);
            if entry.kind == Kind::Dir {
                let skipped = entry.ignored
                    || name.starts_with(['.', '@', '+'])
                    || matches!(name, "__tests__" | "node_modules" | "generated")
                    || disk.has(&path, "package.json");
                if !skipped {
                    visit(disk, &path, depth + 1, entry_file, out);
                }
            } else if name.ends_with(".rs") && !name.starts_with('-') {
                let depth = match path == entry_file {
                    true => 0,
                    false => depth + usize::from(name != "mod.rs"),
                };
                out.push((path, depth));
            }
        }
    }
    let mut out = Vec::new();
    if let Some(entry) = &package.entry {
        let dir = entry.parent().unwrap_or(entry);
        visit(disk, dir, 0, entry, &mut out);
        let mut at = 0;
        while let Some((file, depth)) = out.get(at).cloned() {
            for path in included_files(disk, &file) {
                if inside(dir, &path) && !out.iter().any(|(known, _)| *known == path) {
                    out.push((path, depth + 1));
                }
            }
            at += 1;
        }
    }
    out
}

struct Found {
    message_id: &'static str,
    message: String,
    span: Range<usize>,
    /// The span to replace, and by what.
    fix: Option<(Range<usize>, String)>,
}

/// What kind of tokens these are.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Within {
    Code,
    Attribute,
    /// The arguments of a macro.
    Call,
    /// `macro_rules!`: who knows in which module this ends up.
    Definition,
}

/// A name that a `use` item imports as a whole.
struct Leaf {
    /// `pub use`, or anything else but a private `use`.
    shown: bool,
    /// Whether it gets another name.
    renamed: bool,
    /// What to delete to import the rest and not this, if that is one piece.
    without: Option<Range<usize>>,
}

/// A name that a path starts with.
struct Named {
    name: String,
    span: Range<usize>,
    /// Where a `::` before it starts.
    root: Option<usize>,
    leaf: Option<Leaf>,
}

struct Source<'a> {
    text: &'a str,
    /// The entry file's name, and whether this is that file.
    entry_name: String,
    entry: bool,
    /// Whether the entry file takes in, or has to, the `use` of every package this one lists.
    wired: bool,
    /// Whether it is certain which modules this file is in.
    placed: bool,
    /// Whether the package can share a crate. One that cannot is held only to how it names those that can.
    movable: bool,
    /// The library names of every package of the workspace, those that can share a crate, and those this
    /// one lists.
    workspace: HashSet<&'a str>,
    flexible: HashSet<&'a str>,
    declared: HashSet<&'a str>,
    /// Outside crates that only other packages of the same crate list.
    borrowed: HashSet<String>,
    /// The names the file's `use` items bring in, with the paths they stand for.
    imports: HashMap<String, Vec<String>>,
    /// The names of the items the file declares.
    items: HashSet<String>,
    found: Vec<Found>,
}

const CRATE_PATH: &str = "crate:: names the crate this package happens to be in: use super:: for the package's own files and for the packages it lists.";
const CRATE_VISIBILITY: &str = "pub(crate) shows this to whichever crate the package is in: write pub(super) for the package, or pub.";

/// The variable about the crate that `env!("…")` or `option_env!("…")` reads, given its arguments. Reading one
/// when the program runs is left alone: a build script gets the folder of its package.
fn env_variable(
    trees: &[TokenTree],
    at: usize,
    arguments: &proc_macro2::Group,
) -> Option<(String, Range<usize>)> {
    let name = ident(trees.get(at.checked_sub(2)?))?;
    if !punct(trees.get(at - 1), '!') || !matches!(name.as_str(), "env" | "option_env") {
        return None;
    }
    let Some(TokenTree::Literal(literal)) = arguments.stream().into_iter().next() else {
        return None;
    };
    let variable = literal.to_string().trim_matches('"').to_string();
    // The version, authors and so on of a shared crate are those of the workspace, whichever crate it is.
    let own = [
        "CARGO_PKG_NAME",
        "CARGO_PKG_DESCRIPTION",
        "CARGO_CRATE_NAME",
    ];
    let about = variable.starts_with("CARGO_MANIFEST_") || own.contains(&variable.as_str());
    about.then(|| (variable, literal.span().byte_range()))
}

/// The path from a module to its package, `depth` modules up.
fn package_path(depth: usize) -> String {
    match depth {
        0 => "self".to_string(),
        _ => vec!["super"; depth].join("::"),
    }
}

/// `known` is how many modules below its package the file is, and `depth` the best guess.
fn check_source(
    plan: &Plan,
    index: usize,
    file: &Path,
    known: Option<usize>,
    depth: usize,
) -> Vec<Finding> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    let start = code_start(&text);
    // A file that does not parse is rustc's to report.
    let Ok(tokens) = text[start..].parse::<TokenStream>() else {
        return Vec::new();
    };
    let Ok(syntax) = syn::parse2::<syn::File>(tokens.clone()) else {
        return Vec::new();
    };
    let depth = known.unwrap_or(depth);
    let package = &plan.packages[index];
    let declared_external = plan.declared_external(index);
    let entry = package.entry.as_deref().unwrap_or(file);
    let mut source = Source {
        text: &text[start..],
        entry_name: file_name(entry),
        entry: entry == file,
        wired: entry == file && (plan.needs_wiring(index) || read_entry_file(entry).wired),
        // Whoever generates a file has to change it.
        placed: known.is_some() && !has_generated_notice(&text),
        movable: package.alone.is_none(),
        workspace: plan.packages.iter().map(|p| p.lib_name.as_str()).collect(),
        flexible: plan
            .packages
            .iter()
            .filter(|p| p.alone.is_none())
            .map(|p| p.lib_name.as_str())
            .collect(),
        declared: plan.declared(index),
        borrowed: (0..plan.packages.len())
            .filter(|other| plan.packages[*other].crate_index == package.crate_index)
            .flat_map(|other| plan.declared_external(other))
            .filter(|name| !declared_external.contains(name))
            .collect(),
        imports: HashMap::new(),
        items: HashSet::new(),
        found: Vec::new(),
    };
    source.bindings(&syntax.items);
    Names {
        source: &mut source,
        depth,
    }
    .visit_file(&syntax);
    let trees: Vec<TokenTree> = tokens.into_iter().collect();
    source.scan(&trees, depth, Within::Code);
    if source.movable {
        source.impls(&syntax.items);
    }
    // What an attribute names is both in the syntax tree and among the tokens.
    let mut found = source.found;
    found.sort_by_key(|found| (found.span.start, found.message_id));
    found.dedup_by_key(|found| (found.span.start, found.message_id));
    findings_in(file, &text, start, found)
}

/// Findings in a file, whose code starts at `start`.
fn findings_in(file: &Path, text: &str, start: usize, found: Vec<Found>) -> Vec<Finding> {
    let line_index = LineIndex::new(text);
    found
        .into_iter()
        .map(|found| {
            let span = start + found.span.start..start + found.span.end;
            let (line, column) = line_index.position(text, span.start);
            let (end_line, end_column) = line_index.position(text, span.end);
            Finding {
                file: display(file),
                rule_id: format!("flatcap/{MOVABLE}"),
                message_id: found.message_id.to_string(),
                message: found.message,
                line,
                column,
                end_line,
                end_column,
                start: span.start as u32,
                end: span.end as u32,
                fix: found.fix.map(|(span, new)| {
                    let span = start + span.start..start + span.end;
                    Fix {
                        file: file.to_path_buf(),
                        old: text[span.clone()].to_string(),
                        span,
                        new,
                    }
                }),
            }
        })
        .collect()
}

fn ident(tree: Option<&TokenTree>) -> Option<String> {
    match tree {
        Some(TokenTree::Ident(ident)) => {
            let name = ident.to_string();
            Some(name.strip_prefix("r#").map(str::to_owned).unwrap_or(name))
        }
        _ => None,
    }
}

fn punct(tree: Option<&TokenTree>, c: char) -> bool {
    matches!(tree, Some(TokenTree::Punct(p)) if p.as_char() == c)
}

fn colons(trees: &[TokenTree], at: usize) -> bool {
    punct(trees.get(at), ':') && punct(trees.get(at + 1), ':')
}

fn group(tree: Option<&TokenTree>, delimiter: Delimiter) -> Option<Vec<TokenTree>> {
    match tree {
        Some(TokenTree::Group(group)) if group.delimiter() == delimiter => {
            Some(group.stream().into_iter().collect())
        }
        _ => None,
    }
}

/// Finds the paths and `use` items that start at a crate: a workspace package has to be named through
/// `super`, and an outside crate has to be listed. The tokens of macros are left to `Source::scan`.
struct Names<'s, 'a> {
    source: &'s mut Source<'a>,
    /// How many modules below the package's own.
    depth: usize,
}

impl<'ast> Visit<'ast> for Names<'_, '_> {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        for attribute in &item.attrs {
            self.visit_attribute(attribute);
        }
        self.depth += 1;
        for item in item.content.iter().flat_map(|(_, items)| items) {
            self.visit_item(item);
        }
        self.depth -= 1;
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        for attribute in &item.attrs {
            self.visit_attribute(attribute);
        }
        let shown = !matches!(item.vis, syn::Visibility::Inherited);
        let root = item
            .leading_colon
            .as_ref()
            .map(|c| c.spans[0].byte_range().start);
        let whole = self.source.with_line_end(item.span().byte_range());
        self.use_tree(&item.tree, root, shown, whole);
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if path.segments.len() > 1 {
            let ident = &path.segments[0].ident;
            let named = Named {
                name: ident.to_string(),
                span: ident.span().byte_range(),
                root: path
                    .leading_colon
                    .as_ref()
                    .map(|c| c.spans[0].byte_range().start),
                leaf: None,
            };
            self.source.crate_name(named, self.depth, Within::Code);
        }
        syn::visit::visit_path(self, path);
    }
}

impl Names<'_, '_> {
    /// `whole` is what to delete if this is all that a `use` imports.
    fn use_tree(
        &mut self,
        tree: &syn::UseTree,
        root: Option<usize>,
        shown: bool,
        whole: Option<Range<usize>>,
    ) {
        let leaf = |renamed, without| {
            Some(Leaf {
                shown,
                renamed,
                without,
            })
        };
        let (ident, leaf) = match tree {
            syn::UseTree::Path(path) => {
                // `name::{self, …}`
                let own = match &*path.tree {
                    syn::UseTree::Group(group) => {
                        group
                            .items
                            .iter()
                            .enumerate()
                            .find_map(|(at, item)| match item {
                                syn::UseTree::Name(name) if name.ident == "self" => {
                                    leaf(false, without_item(&group.items, at))
                                }
                                syn::UseTree::Rename(rename) if rename.ident == "self" => {
                                    leaf(true, None)
                                }
                                _ => None,
                            })
                    }
                    _ => None,
                };
                (&path.ident, own)
            }
            syn::UseTree::Name(name) => (&name.ident, leaf(false, whole)),
            syn::UseTree::Rename(rename) => (&rename.ident, leaf(true, None)),
            syn::UseTree::Group(group) => {
                for tree in &group.items {
                    self.use_tree(tree, root, shown, None);
                }
                return;
            }
            syn::UseTree::Glob(_) => return,
        };
        let named = Named {
            name: ident.to_string(),
            span: ident.span().byte_range(),
            root,
            leaf,
        };
        self.source.crate_name(named, self.depth, Within::Code);
    }
}

/// The item of a list and the comma that goes with it. Nothing if it is the only one.
fn without_item(
    items: &syn::punctuated::Punctuated<syn::UseTree, syn::Token![,]>,
    at: usize,
) -> Option<Range<usize>> {
    let span = |at: usize| Some(items.get(at)?.span().byte_range());
    match span(at + 1) {
        Some(next) => Some(span(at)?.start..next.start),
        None => Some(span(at.checked_sub(1)?)?.end..span(at)?.end),
    }
}

impl<'a> Source<'a> {
    /// A range with the end of its line, when nothing else follows on that line.
    fn with_line_end(&self, range: Range<usize>) -> Option<Range<usize>> {
        let rest = &self.text[range.end..];
        let line = rest.split_inclusive('\n').next().unwrap_or_default();
        line.trim()
            .is_empty()
            .then(|| range.start..range.end + line.len())
    }

    fn report(&mut self, message_id: &'static str, span: Range<usize>, message: String) {
        self.report_with(message_id, span, message, None);
    }

    fn report_with(
        &mut self,
        message_id: &'static str,
        span: Range<usize>,
        message: String,
        fix: Option<(Range<usize>, String)>,
    ) {
        self.found.push(Found {
            message_id,
            message,
            span,
            fix,
        });
    }

    /// Whether what a path means here is certain enough to rewrite it.
    fn certain(&self, within: Within) -> bool {
        self.placed && within != Within::Definition
    }

    /// Reads one module's tokens; `depth` is how many modules it is below the package's own.
    fn scan(&mut self, trees: &[TokenTree], depth: usize, within: Within) {
        for (at, tree) in trees.iter().enumerate() {
            let span = tree.span().byte_range();
            match tree {
                TokenTree::Group(inner) => self.scan_group(trees, at, inner, depth, within),
                TokenTree::Literal(literal) => {
                    self.literal(&literal.to_string(), span, depth, within);
                }
                TokenTree::Ident(_) => {
                    let name = ident(trees.get(at)).unwrap();
                    let path_before = at >= 2 && colons(trees, at - 2);
                    let dollar = at > 0 && punct(trees.get(at - 1), '$');
                    match name.as_str() {
                        "crate" if self.movable && !dollar => {
                            self.scan_crate(trees, at, span, depth, within);
                        }
                        "pub" if self.movable => self.scan_pub(trees, at, span, depth, within),
                        "super" if self.movable && !path_before && colons(trees, at + 1) => {
                            self.supers(trees, at, 0, depth, span);
                        }
                        "crate" | "self" | "Self" | "super" => {}
                        _ if within != Within::Code && !dollar && colons(trees, at + 1) => {
                            self.scan_name(name, trees, at, span, depth, within);
                        }
                        _ => {}
                    }
                }
                TokenTree::Punct(_) => {}
            }
        }
    }

    fn scan_group(
        &mut self,
        trees: &[TokenTree],
        at: usize,
        group: &proc_macro2::Group,
        depth: usize,
        within: Within,
    ) {
        let after = |back: usize, c| at >= back && punct(trees.get(at - back), c);
        let word = |back: usize| match at >= back {
            true => ident(trees.get(at - back)),
            false => None,
        };
        let attribute = group.delimiter() == Delimiter::Bracket
            && (after(1, '#') || (after(1, '!') && after(2, '#')));
        let definition =
            (word(1).is_some() && after(2, '!') && word(3).as_deref() == Some("macro_rules"))
                || word(2).as_deref() == Some("macro")
                || word(3).as_deref() == Some("macro");
        let within = match within {
            Within::Attribute | Within::Definition => within,
            _ if definition => Within::Definition,
            _ if attribute => Within::Attribute,
            _ if after(1, '!') && word(2).is_some() => Within::Call,
            _ => within,
        };
        let module = group.delimiter() == Delimiter::Brace && word(2).as_deref() == Some("mod");
        let inner: Vec<TokenTree> = group.stream().into_iter().collect();
        // Doc comments are attributes too, and only text.
        if !attribute || ident(inner.first()).as_deref() != Some("doc") {
            self.scan(&inner, depth + usize::from(module), within);
        }
    }

    fn scan_crate(
        &mut self,
        trees: &[TokenTree],
        at: usize,
        span: Range<usize>,
        depth: usize,
        within: Within,
    ) {
        let before = at
            .checked_sub(1)
            .and_then(|before| ident(trees.get(before)));
        if colons(trees, at + 1) {
            let fix = self
                .certain(within)
                .then(|| (span.clone(), package_path(depth)));
            self.report_with("cratePath", span, CRATE_PATH.to_string(), fix);
        } else if before.as_deref() == Some("in") {
            let fix = self
                .certain(within)
                .then(|| (span.clone(), package_path(depth)));
            self.report_with("crateVisibility", span, CRATE_VISIBILITY.to_string(), fix);
        } else if ident(trees.get(at + 1)).as_deref() == Some("as") {
            self.report("cratePath", span, CRATE_PATH.to_string());
        }
    }

    fn scan_pub(
        &mut self,
        trees: &[TokenTree],
        at: usize,
        span: Range<usize>,
        depth: usize,
        within: Within,
    ) {
        let scope =
            group(trees.get(at + 1), Delimiter::Parenthesis).and_then(|inner| ident(inner.first()));
        if scope.as_deref() == Some("crate") {
            let end = trees[at + 1].span().byte_range().end;
            let next = trees.get(at + 2);
            let fix = self.certain(within).then(|| match depth {
                // Private to the package is what no visibility means here. A macro may want to be given one.
                0 if within == Within::Code || matches!(next, Some(TokenTree::Ident(_))) => {
                    let rest = &self.text[end..];
                    let space = rest.len() - rest.trim_start().len();
                    (span.start..end + space, String::new())
                }
                0 => (span.start..end, "pub(self)".to_string()),
                1 => (span.start..end, "pub(super)".to_string()),
                _ => (span.start..end, format!("pub(in {})", package_path(depth))),
            });
            self.report_with("crateVisibility", span, CRATE_VISIBILITY.to_string(), fix);
        } else if scope.as_deref() == Some("super") && depth == 0 {
            self.report(
                "outsideVisibility",
                span,
                "pub(super) in the entry file shows this to the rest of the crate: write pub, or leave it private.".to_string(),
            );
        }
    }

    /// A name before `::` among tokens that are not part of the syntax tree.
    fn scan_name(
        &mut self,
        name: String,
        trees: &[TokenTree],
        at: usize,
        span: Range<usize>,
        depth: usize,
        within: Within,
    ) {
        let mut root = None;
        if at >= 2 && colons(trees, at - 2) {
            // After a name or a `>`, the `::` continues a path.
            let continues =
                at >= 3 && (ident(trees.get(at - 3)).is_some() || punct(trees.get(at - 3), '>'));
            if continues {
                return;
            }
            root = Some(trees[at - 2].span().byte_range().start);
        }
        // `value.name::<T>()` and `name::<T>()`.
        if (at > 0 && punct(trees.get(at - 1), '.')) || punct(trees.get(at + 3), '<') {
            return;
        }
        let named = Named {
            name,
            span,
            root,
            leaf: None,
        };
        self.crate_name(named, depth, within);
    }

    /// Follows `super::super::name` from the `super` at `at`, `count` of them already read.
    fn supers(
        &mut self,
        trees: &[TokenTree],
        mut at: usize,
        mut count: usize,
        depth: usize,
        span: Range<usize>,
    ) {
        while ident(trees.get(at)).as_deref() == Some("super") {
            count += 1;
            if count > depth {
                self.report(
                    "outsidePath",
                    span,
                    "this super:: leaves the package: name another package as super::<its crate name>, and list it in cargo.dependencies.".to_string(),
                );
                return;
            }
            if !colons(trees, at + 1) {
                return;
            }
            at += 3;
        }
        if let Some(inner) = group(trees.get(at), Delimiter::Brace) {
            for leaf in leaves(&inner) {
                let span = inner[leaf].span().byte_range();
                self.supers(&inner, leaf, count, depth, span);
            }
        } else if let (Some(name), true) = (ident(trees.get(at)), count == depth) {
            let span = trees[at].span().byte_range();
            self.undeclared(&name, span);
        }
    }

    fn undeclared(&mut self, name: &str, span: Range<usize>) {
        if self.workspace.contains(name) && !self.declared.contains(name) {
            self.report(
                "undeclaredPackage",
                span,
                format!("{name} is not in the cargo.dependencies of this package."),
            );
        }
    }

    fn literal(&mut self, literal: &str, span: Range<usize>, depth: usize, within: Within) {
        let Some(value) = literal.strip_prefix('"') else {
            return;
        };
        if within == Within::Attribute {
            // Such as #[serde(with = "crate::codec")].
            let Some((name, _)) = value.split_once("::") else {
                return;
            };
            let first = span.start + 1..span.start + 1 + name.len();
            if name != "crate" {
                let named = Named {
                    name: name.to_string(),
                    span: first,
                    root: None,
                    leaf: None,
                };
                self.crate_name(named, depth, within);
            } else if self.movable {
                let fix = self.certain(within).then(|| (first, package_path(depth)));
                self.report_with("cratePath", span, CRATE_PATH.to_string(), fix);
            }
        }
    }

    fn bindings(&mut self, items: &[syn::Item]) {
        fn add(
            tree: &syn::UseTree,
            path: &mut Vec<String>,
            out: &mut HashMap<String, Vec<String>>,
        ) {
            let mut bind = |name: String, last: String| {
                let mut path = path.clone();
                if last != "self" {
                    path.push(last);
                }
                out.insert(name, path);
            };
            match tree {
                syn::UseTree::Path(p) => {
                    path.push(p.ident.to_string());
                    add(&p.tree, path, out);
                    path.pop();
                }
                syn::UseTree::Name(n) if n.ident == "self" => {
                    let name = path.last().cloned().unwrap_or_default();
                    bind(name, "self".to_string());
                }
                syn::UseTree::Name(n) => bind(n.ident.to_string(), n.ident.to_string()),
                syn::UseTree::Rename(r) => bind(r.rename.to_string(), r.ident.to_string()),
                syn::UseTree::Group(g) => {
                    for tree in &g.items {
                        add(tree, path, out);
                    }
                }
                syn::UseTree::Glob(_) => {}
            }
        }
        for item in items {
            let declared = match item {
                syn::Item::Use(item) => {
                    add(&item.tree, &mut Vec::new(), &mut self.imports);
                    continue;
                }
                syn::Item::Mod(item) => {
                    if let Some((_, items)) = &item.content {
                        self.bindings(items);
                    }
                    &item.ident
                }
                syn::Item::Struct(item) => &item.ident,
                syn::Item::Enum(item) => &item.ident,
                syn::Item::Union(item) => &item.ident,
                syn::Item::Trait(item) => &item.ident,
                syn::Item::Type(item) => &item.ident,
                _ => continue,
            };
            self.items.insert(declared.to_string());
        }
    }

    /// A name at the start of a path, which stands for a crate unless the file gives it a meaning.
    fn crate_name(&mut self, named: Named, depth: usize, within: Within) {
        let name = named.name.as_str();
        let imported =
            |path: &Vec<String>| path.len() > 1 || path.first().is_some_and(|p| p != name);
        if named.root.is_none()
            && (self.items.contains(name) || self.imports.get(name).is_some_and(imported))
        {
            return;
        }
        if !self.workspace.contains(name) {
            if self.movable && self.borrowed.contains(name) {
                self.report(
                    "undeclaredCrate",
                    named.span,
                    format!("{name} is not in the cargo.dependencies of this package: another package of the same crate lists it."),
                );
            }
            return;
        }
        if !self.declared.contains(name) {
            if self.movable {
                self.undeclared(name, named.span);
            }
            return;
        }
        let start = named.root.unwrap_or(named.span.start);
        let certain = self.certain(within);
        let concerned = self.movable || self.flexible.contains(name);
        if self.entry && depth == 0 {
            match named.leaf {
                Some(Leaf {
                    renamed: false,
                    shown,
                    without,
                }) if self.wired => {
                    let instead = match shown {
                        true => "re-export what it holds, or give it another name",
                        false => "remove this",
                    };
                    let without = without.filter(|_| certain && !shown);
                    self.report_with(
                        "repeatedPackage",
                        named.span,
                        format!(
                            "{WIRING_FILE} already brings in {name} under this name: {instead}."
                        ),
                        without.map(|range| (range, String::new())),
                    );
                }
                // The package may be a module of this crate.
                _ if named.root.is_some() && concerned => {
                    let fix = certain.then(|| (start..named.span.start, String::new()));
                    self.report_with(
                        "cratePackage",
                        named.span,
                        format!("write {name} without the leading ::, which works whether or not that package is a crate."),
                        fix,
                    );
                }
                _ => {}
            }
            return;
        }
        if !concerned {
            return;
        }
        if !self.entry && named.leaf.is_some_and(|leaf| leaf.shown) {
            let message = format!("only {} can re-export {name} as a whole, because {WIRING_FILE} brings it in with a private use otherwise: do that there, or re-export what it holds.", self.entry_name);
            self.report("packageReexport", named.span, message);
            return;
        }
        let fix = (start..named.span.start, "super::".repeat(depth));
        let message = format!("write super::{name}, which works whether or not that package is a crate. Only {} names it without super.", self.entry_name);
        self.report_with("cratePackage", named.span, message, certain.then_some(fix));
    }

    fn impls(&mut self, items: &[syn::Item]) {
        for item in items {
            match item {
                syn::Item::Impl(item) => self.implementation(item),
                syn::Item::Mod(item) => {
                    if let Some((_, items)) = &item.content {
                        self.impls(items);
                    }
                }
                _ => {}
            }
        }
    }

    /// Reports an `impl` that Rust allows only in the crate of the type or trait it is for.
    fn implementation(&mut self, item: &syn::ItemImpl) {
        let generics: HashSet<String> = item
            .generics
            .type_params()
            .map(|p| p.ident.to_string())
            .collect();
        let target = self.origin_of_type(&item.self_ty, &generics);
        let span = { item.self_ty.span().byte_range() };
        let Some((_, path, _)) = &item.trait_ else {
            if let Origin::Package(name) = target {
                self.report(
                    "foreignImpl",
                    span,
                    format!("this type belongs to {name}, and only its own crate can add methods to it: move the impl there, or write a function or a trait here."),
                );
            }
            return;
        };
        let implemented = self.origin(path, &generics);
        let owner = match (&target, &implemented) {
            (Origin::Package(name), Origin::Package(_) | Origin::Outside)
            | (Origin::Outside, Origin::Package(name)) => name.clone(),
            _ => return,
        };
        // `impl From<Mine> for Theirs` is allowed: the trait's arguments include a type of this package.
        let mine = path
            .segments
            .iter()
            .any(|segment| match &segment.arguments {
                syn::PathArguments::AngleBracketed(args) => args.args.iter().any(|arg| {
                    matches!(arg, syn::GenericArgument::Type(ty)
                    if matches!(self.origin_of_type(ty, &generics), Origin::Own | Origin::Unknown))
                }),
                _ => false,
            });
        if !mine {
            self.report(
                "foreignImpl",
                span,
                format!("neither the trait nor the type is this package's, and Rust allows that only in the crate that has one of them: move the impl to {owner}, or wrap the type."),
            );
        }
    }

    fn origin_of_type(&self, ty: &syn::Type, generics: &HashSet<String>) -> Origin {
        match ty {
            syn::Type::Reference(inner) => self.origin_of_type(&inner.elem, generics),
            syn::Type::Paren(inner) => self.origin_of_type(&inner.elem, generics),
            syn::Type::Group(inner) => self.origin_of_type(&inner.elem, generics),
            syn::Type::Path(path) if path.qself.is_none() => {
                // Rust looks through a Box to what it holds.
                if let Some(last) = path.path.segments.last().filter(|s| s.ident == "Box") {
                    if let syn::PathArguments::AngleBracketed(args) = &last.arguments {
                        if let Some(syn::GenericArgument::Type(inner)) = args.args.first() {
                            return self.origin_of_type(inner, generics);
                        }
                    }
                }
                self.origin(&path.path, generics)
            }
            syn::Type::TraitObject(object) => object
                .bounds
                .iter()
                .find_map(|bound| match bound {
                    syn::TypeParamBound::Trait(bound) => Some(self.origin(&bound.path, generics)),
                    _ => None,
                })
                .unwrap_or(Origin::Unknown),
            syn::Type::Array(_)
            | syn::Type::BareFn(_)
            | syn::Type::Never(_)
            | syn::Type::Ptr(_)
            | syn::Type::Slice(_)
            | syn::Type::Tuple(_) => Origin::Outside,
            _ => Origin::Unknown,
        }
    }

    fn origin(&self, path: &syn::Path, generics: &HashSet<String>) -> Origin {
        let mut parts: Vec<String> = path.segments.iter().map(|s| s.ident.to_string()).collect();
        if parts.len() == 1 && generics.contains(&parts[0]) {
            return Origin::Outside;
        }
        // An import can start at another import, but not go round in circles for long.
        for _ in 0..8 {
            let first = parts[0].clone();
            if self.items.contains(&first) {
                return Origin::Own;
            }
            match self.imports.get(&first) {
                Some(import) if import.first() != Some(&first) => {
                    parts = import.iter().chain(&parts[1..]).cloned().collect();
                }
                _ => break,
            }
        }
        let start = parts
            .iter()
            .position(|part| !matches!(part.as_str(), "super" | "self"))
            .unwrap_or(parts.len());
        let Some(name) = parts.get(start) else {
            return Origin::Unknown;
        };
        if self.workspace.contains(name.as_str()) {
            return Origin::Package(name.clone());
        }
        if start > 0 || name == "crate" {
            return Origin::Own;
        }
        if parts.len() > 1 || PRELUDE_TRAITS.contains(&name.as_str()) {
            return Origin::Outside;
        }
        if name.starts_with(|c: char| c.is_ascii_lowercase())
            || matches!(name.as_str(), "String" | "Vec" | "Option" | "Result")
        {
            return Origin::Outside;
        }
        Origin::Unknown
    }
}

#[derive(Debug)]
enum Origin {
    Own,
    /// Another package of the workspace, by library name.
    Package(String),
    /// The standard library, or a crate from outside the workspace.
    Outside,
    Unknown,
}

/// Where each entry of a `{…}` in a path starts.
fn leaves(trees: &[TokenTree]) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut fresh = true;
    for (at, tree) in trees.iter().enumerate() {
        if punct(Some(tree), ',') {
            fresh = true;
        } else if fresh {
            starts.push(at);
            fresh = false;
        }
    }
    starts
}
