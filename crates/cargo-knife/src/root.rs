//! The root file of a crate that can be cut: modules, and nothing else.

use std::collections::{BTreeMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use syn::spanned::Spanned;
use syn::{Expr, ExprLit, Item, ItemMod, Lit, LitStr, Meta, MetaNameValue};

/// The name under which a slice has the one before it.
pub const EARLIER: &str = "earlier_slices";
/// Folders with code that is not compiled with the modules around it.
const OTHER_FOLDERS: [&str; 2] = ["node_modules", "target"];
const TEST_FOLDERS: [&str; 4] = ["tests", "__tests__", "benches", "examples"];

pub struct Root {
    text: String,
    items: Vec<Declaration>,
    pub modules: Vec<Entry>,
}

/// A module of the root file.
#[derive(Default)]
pub struct Entry {
    pub name: String,
    /// The files that its declarations name.
    files: Vec<PathBuf>,
    /// The features without which it is not there.
    features: Vec<String>,
}

/// One `mod` in the root file. A module can have several, for different platforms.
struct Declaration {
    /// Which module it declares.
    module: usize,
    /// Where it is, with its attributes.
    place: Range<usize>,
    /// Where the string with its path is, and that path.
    path: Option<(Range<usize>, String)>,
}

impl Root {
    pub fn read(file: &Path) -> Result<Root, String> {
        let shown = file.display();
        let text = std::fs::read_to_string(file);
        let text = text.map_err(|error| format!("cannot read {shown}: {error}"))?;
        let parsed = syn::parse_file(&text).map_err(|error| {
            let at = error.span().start();
            format!("{shown}:{}:{}: {error}", at.line, at.column + 1)
        })?;
        let folder = file.parent().unwrap_or(Path::new("")).to_path_buf();
        let mut items = Vec::new();
        let mut modules: Vec<Entry> = Vec::new();
        for item in &parsed.items {
            let line = item.span().start().line;
            let Item::Mod(module) = item else {
                return Err(format!(
                    "{shown}:{line}: only a file with nothing but modules can be cut into slices"
                ));
            };
            let name = module.ident.to_string();
            let path = path_of(module);
            if path.is_none() && names_files(module) {
                return Err(format!(
                    "{shown}:{line}: {name} needs a #[path] to be cut into slices"
                ));
            }
            let known = modules.iter().position(|known| known.name == name);
            let index = known.unwrap_or(modules.len());
            if known.is_none() {
                modules.push(Entry {
                    name,
                    features: features_of(module),
                    ..Entry::default()
                });
            }
            list_files(module, &folder, &mut modules[index].files);
            items.push(Declaration {
                module: index,
                place: item.span().byte_range(),
                path: path.map(|path| (path.span().byte_range(), path.value())),
            });
        }
        Ok(Root {
            text,
            items,
            modules,
        })
    }

    /// The root file of a slice: this one, with spaces in place of the modules that are not in the slice, so that each
    /// of the others stays on its line. The compiler gets it from its standard input, where paths start in the working
    /// directory. `folder` is the way from there.
    pub fn slice(&self, modules: &[usize], folder: &Path, has_earlier: bool) -> String {
        let mut out = String::with_capacity(self.text.len() + 200);
        let mut done = 0;
        for (index, item) in self.items.iter().enumerate() {
            out.push_str(&self.text[done..item.place.start]);
            if index == 0 && has_earlier {
                out.push_str(&format!("#[allow(unused_imports)] pub use {EARLIER}::*; "));
            }
            done = item.place.end;
            let code = &self.text[item.place.clone()];
            if !modules.contains(&item.module) {
                out.extend(
                    code.chars()
                        .map(|char| if char == '\n' { '\n' } else { ' ' }),
                );
            } else if let Some((place, path)) = &item.path {
                let path = folder.join(path).display().to_string();
                out.push_str(&self.text[item.place.start..place.start]);
                out.push_str(&format!("{path:?}"));
                out.push_str(&self.text[place.end..item.place.end]);
            } else {
                out.push_str(code);
            }
        }
        out.push_str(&self.text[done..]);
        out
    }

    /// The bytes of the source of each module, and 0 for those that are not there with these features. It is only for
    /// slices of about the same size, so it counts every Rust file in the folder of a module.
    pub fn sizes(&self, features: &HashSet<&str>, tests: bool) -> Vec<u64> {
        let mut folders: BTreeMap<&Path, usize> = BTreeMap::new();
        for file in self.modules.iter().flat_map(|module| &module.files) {
            *folders.entry(folder_of(file)).or_default() += 1;
        }
        let size = |file: &PathBuf| match folders[folder_of(file)] {
            1 => folder_size(folder_of(file), &folders, tests),
            // The folder is not its own.
            _ => file_size(file),
        };
        let sizes = self.modules.iter().map(|module| {
            let mut needed = module.features.iter();
            match needed.all(|feature| features.contains(feature.as_str())) {
                true => module.files.iter().map(size).sum::<u64>().max(1),
                false => 0,
            }
        });
        sizes.collect()
    }
}

fn folder_of(file: &Path) -> &Path {
    file.parent().unwrap_or(Path::new(""))
}

fn file_size(file: &Path) -> u64 {
    std::fs::metadata(file).map_or(0, |file| file.len())
}

/// The Rust files in a folder, without the folders of other modules.
fn folder_size(folder: &Path, others: &BTreeMap<&Path, usize>, tests: bool) -> u64 {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let sizes = entries.map(|entry| {
        let (path, name) = (entry.path(), entry.file_name());
        let name = name.to_string_lossy();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => {
                let skipped = name.starts_with('.')
                    || OTHER_FOLDERS.contains(&&*name)
                    || (!tests && TEST_FOLDERS.contains(&&*name))
                    || others.contains_key(path.as_path());
                match skipped {
                    true => 0,
                    false => folder_size(&path, others, tests),
                }
            }
            Ok(kind) if kind.is_file() && name.ends_with(".rs") => file_size(&path),
            _ => 0,
        }
    });
    sizes.sum()
}

/// The string of a module's `#[path = "…"]`.
fn path_of(module: &ItemMod) -> Option<&LitStr> {
    module.attrs.iter().find_map(|attribute| {
        let Meta::NameValue(pair) = &attribute.meta else {
            return None;
        };
        string(pair).filter(|_| pair.path.is_ident("path"))
    })
}

fn string(pair: &MetaNameValue) -> Option<&LitStr> {
    match &pair.value {
        Expr::Lit(ExprLit {
            lit: Lit::Str(text),
            ..
        }) => Some(text),
        _ => None,
    }
}

/// Whether the compiler looks for a file for a module, or for one written inside it.
fn names_files(module: &ItemMod) -> bool {
    let Some((_, items)) = &module.content else {
        return true;
    };
    let mut inner = items.iter().filter_map(|item| match item {
        Item::Mod(inner) => Some(inner),
        _ => None,
    });
    inner.any(names_files)
}

/// The files that a module and those written inside it name with `#[path]`.
fn list_files(module: &ItemMod, folder: &Path, out: &mut Vec<PathBuf>) {
    let Some(path) = path_of(module) else {
        return;
    };
    let path = match path.value() {
        here if here == "." => folder.to_path_buf(),
        path => folder.join(path),
    };
    match &module.content {
        None => out.push(path),
        Some((_, items)) => {
            for item in items {
                if let Item::Mod(inner) = item {
                    list_files(inner, &path, out);
                }
            }
        }
    }
}

/// The features that a module needs, as far as a `#[cfg(feature = "…")]` says it. Others change only its size.
fn features_of(module: &ItemMod) -> Vec<String> {
    let conditions = module
        .attrs
        .iter()
        .filter(|attribute| attribute.path().is_ident("cfg"));
    let features = conditions.filter_map(|condition| {
        let pair: MetaNameValue = condition.parse_args().ok()?;
        string(&pair)
            .filter(|_| pair.path.is_ident("feature"))
            .map(LitStr::value)
    });
    features.collect()
}
