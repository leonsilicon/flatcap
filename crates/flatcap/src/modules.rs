//! The checks of a workspace whose Cargo manifests flatcap generates: `rust-packages`, about package.json
//! and the generated files, and `movable-rust-packages`, about Rust code that would stop compiling when
//! flatcap puts its package in another crate.
//!
//! Which packages share a crate can change with any dependency in the workspace, so the rule goes by what a
//! package's own code says, and not by the crate it is in now.

use crate::crates::{plan, Plan, RustPackage, WIRING_FILE};
use crate::disk::{Disk, Kind, PackageInfo};
use crate::paths::*;
use crate::workspace::Root;
use crate::{finding_about, Finding, LineIndex};
use proc_macro2::{Delimiter, TokenStream, TokenTree};
use rayon::prelude::*;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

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
            finding_about(root, &manifest, PACKAGES, "invalidRustPackage", message)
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
    let sources: Vec<(usize, PathBuf, usize)> = (0..plan.packages.len())
        .into_par_iter()
        // A crate of its own with only a library must still not count on the crates of others.
        .filter(|index| {
            let package = &plan.packages[*index];
            package.alone.is_none() || !package.has_other_targets()
        })
        .flat_map_iter(|index| {
            rust_files(root.disk, &plan.packages[index])
                .into_iter()
                .map(move |(file, depth)| (index, file, depth))
        })
        .filter(|(_, file, _)| wanted(file))
        .collect();
    findings.par_extend(
        sources
            .par_iter()
            .with_max_len(4)
            .flat_map_iter(|(index, file, depth)| check_source(&plan, *index, file, *depth)),
    );
    findings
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

/// A package's own Rust files, each with how many modules deep it is: the entry file is at 0.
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
}

struct Source<'a> {
    /// The entry file's name, and whether this is that file.
    entry_name: String,
    entry: bool,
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

fn check_source(plan: &Plan, index: usize, file: &Path, depth: usize) -> Vec<Finding> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return Vec::new();
    };
    // A file that does not parse is rustc's to report.
    let Ok(syntax) = syn::parse_file(&text) else {
        return Vec::new();
    };
    let Ok(tokens) = text.parse::<TokenStream>() else {
        return Vec::new();
    };
    let package = &plan.packages[index];
    let declared_external = plan.declared_external(index);
    let entry = package.entry.as_deref().unwrap_or(file);
    let mut source = Source {
        entry_name: file_name(entry),
        entry: entry == file,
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
    source.uses(&syntax.items);
    if source.movable {
        let trees: Vec<TokenTree> = tokens.into_iter().collect();
        source.scan(&trees, depth, false);
        source.impls(&syntax.items);
    }
    let line_index = LineIndex::new(&text);
    source
        .found
        .into_iter()
        .map(|found| {
            let (line, column) = line_index.position(&text, found.span.start);
            let (end_line, end_column) = line_index.position(&text, found.span.end);
            Finding {
                file: display(file),
                rule_id: format!("flatcap/{MOVABLE}"),
                message_id: found.message_id.to_string(),
                message: found.message,
                line,
                column,
                end_line,
                end_column,
                start: found.span.start as u32,
                end: found.span.end as u32,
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

impl<'a> Source<'a> {
    fn report(&mut self, message_id: &'static str, span: Range<usize>, message: String) {
        self.found.push(Found {
            message_id,
            message,
            span,
        });
    }

    /// Reads one module's tokens; `depth` is how many modules it is below the package's own.
    fn scan(&mut self, trees: &[TokenTree], depth: usize, attribute: bool) {
        let mut at = 0;
        while at < trees.len() {
            let span = trees[at].span().byte_range();
            match &trees[at] {
                TokenTree::Group(inner) => {
                    let after = |back: usize, c| at >= back && punct(trees.get(at - back), c);
                    let opens = inner.delimiter() == Delimiter::Bracket
                        && (after(1, '#') || (after(1, '!') && after(2, '#')));
                    let attribute = attribute || opens;
                    let module = inner.delimiter() == Delimiter::Brace
                        && at >= 2
                        && ident(trees.get(at - 2)).as_deref() == Some("mod");
                    let inner: Vec<TokenTree> = inner.stream().into_iter().collect();
                    // Doc comments are attributes too, and only text.
                    if !opens || ident(inner.first()).as_deref() != Some("doc") {
                        self.scan(&inner, depth + usize::from(module), attribute);
                    }
                }
                TokenTree::Literal(literal) => self.literal(&literal.to_string(), span, attribute),
                TokenTree::Ident(_) => {
                    let name = ident(trees.get(at)).unwrap();
                    let path_before = at >= 2 && colons(trees, at - 2);
                    match name.as_str() {
                        "crate" if at > 0 && punct(trees.get(at - 1), '$') => {}
                        "crate" if colons(trees, at + 1) => self.report(
                            "cratePath",
                            span,
                            "crate:: names the crate this package happens to be in: use super:: for the package's own files and for the packages it lists.".to_string(),
                        ),
                        "pub" => {
                            let scope = group(trees.get(at + 1), Delimiter::Parenthesis)
                                .and_then(|inner| ident(inner.first()));
                            if scope.as_deref() == Some("crate") {
                                self.report(
                                    "crateVisibility",
                                    span,
                                    "pub(crate) shows this to whichever crate the package is in: write pub(super) for the package, or pub.".to_string(),
                                );
                            } else if scope.as_deref() == Some("super") && depth == 0 {
                                self.report(
                                    "outsideVisibility",
                                    span,
                                    "pub(super) in the entry file shows this to the rest of the crate: write pub, or leave it private.".to_string(),
                                );
                            }
                        }
                        "super" if !path_before && colons(trees, at + 1) => {
                            self.supers(trees, at, 0, depth, span);
                        }
                        _ => {}
                    }
                }
                TokenTree::Punct(_) => {}
            }
            at += 1;
        }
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

    fn literal(&mut self, literal: &str, span: Range<usize>, attribute: bool) {
        let Some(value) = literal.strip_prefix('"') else {
            return;
        };
        if attribute && value.starts_with("crate::") {
            self.report(
                "cratePath",
                span,
                "crate:: names the crate this package happens to be in: use super:: for the package's own files and for the packages it lists.".to_string(),
            );
        } else if !attribute
            && (value.starts_with("CARGO_PKG_")
                || value.starts_with("CARGO_MANIFEST_")
                || value == "CARGO_CRATE_NAME\"")
        {
            self.report(
                "crateVariable",
                span,
                format!("{literal} describes the crate this package happens to be in: name a file relative to the source file, with include_str! or file!."),
            );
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

    /// `use` items that start at a crate: a workspace package has to be named through `super`, and an outside
    /// crate has to be listed.
    fn uses(&mut self, items: &[syn::Item]) {
        fn roots(tree: &syn::UseTree, out: &mut Vec<(String, Range<usize>)>) {
            let ident = match tree {
                syn::UseTree::Path(p) => &p.ident,
                syn::UseTree::Name(n) => &n.ident,
                syn::UseTree::Rename(r) => &r.ident,
                syn::UseTree::Group(g) => return g.items.iter().for_each(|t| roots(t, out)),
                syn::UseTree::Glob(_) => return,
            };
            out.push((ident.to_string(), ident.span().byte_range()));
        }
        for item in items {
            match item {
                syn::Item::Use(item) => {
                    let mut found = Vec::new();
                    roots(&item.tree, &mut found);
                    for (name, span) in found {
                        self.crate_name(&name, span);
                    }
                }
                syn::Item::Mod(item) => {
                    if let Some((_, items)) = &item.content {
                        self.uses(items);
                    }
                }
                _ => {}
            }
        }
        let paths = {
            use syn::visit::Visit;
            struct Paths(Vec<(String, Range<usize>)>);
            impl<'ast> Visit<'ast> for Paths {
                fn visit_path(&mut self, path: &'ast syn::Path) {
                    if path.segments.len() > 1 {
                        let ident = &path.segments[0].ident;
                        self.0.push((ident.to_string(), ident.span().byte_range()));
                    }
                    syn::visit::visit_path(self, path);
                }
                // The caller goes through nested modules itself.
                fn visit_item_mod(&mut self, _: &'ast syn::ItemMod) {}
            }
            let mut paths = Paths(Vec::new());
            for item in items {
                paths.visit_item(item);
            }
            paths.0
        };
        for (name, span) in paths {
            self.crate_name(&name, span);
        }
    }

    /// A name at the start of a path, which stands for a crate unless the file gives it a meaning.
    fn crate_name(&mut self, name: &str, span: Range<usize>) {
        if self.items.contains(name) {
            return;
        }
        if self
            .imports
            .get(name)
            .is_some_and(|path| path.len() > 1 || path.first().is_some_and(|first| first != name))
        {
            return;
        }
        if !self.movable {
            if self.declared.contains(name) && self.flexible.contains(name) && !self.entry {
                self.unwired(name, span);
            }
        } else if self.workspace.contains(name) {
            if !self.declared.contains(name) {
                self.undeclared(name, span);
            } else if !self.entry {
                self.unwired(name, span);
            }
        } else if self.borrowed.contains(name) {
            self.report(
                "undeclaredCrate",
                span,
                format!("{name} is not in the cargo.dependencies of this package: another package of the same crate lists it."),
            );
        }
    }

    fn unwired(&mut self, name: &str, span: Range<usize>) {
        self.report(
            "cratePackage",
            span,
            format!("write super::{name}, which works whether or not that package is a crate. Only {} names it without super.", self.entry_name),
        );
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
        let span = {
            use syn::spanned::Spanned;
            item.self_ty.span().byte_range()
        };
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
