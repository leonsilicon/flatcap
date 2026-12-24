//! Cuts one large crate into slices: crates of their own, each of which needs the one before it.
//!
//! The compiler holds a whole crate in memory, so what a crate takes grows with it. A slice has some of the
//! modules of the crate's root, and re-exports the slice before it. A path such as `crate::a` so leads to the same
//! module from everywhere, and no code has to change. The crate itself keeps the last part of its modules, its name
//! and its programs; whatever depends on it does not see the slices.
//!
//! It is for tools that generate a crate, and it writes nothing itself: [`slice`] returns the files. The README says
//! what the crate has to be like.

mod cut;

pub use cut::{cut, groups};

use std::collections::BTreeMap;
use std::path::Path;
use toml::{Table, Value};

/// The name under which a slice, and at last the crate itself, depends on the slice before it.
const EARLIER: &str = "earlier-slices";
/// The kinds of targets that stay with the crate itself.
const PROGRAMS: [&str; 4] = ["bin", "test", "bench", "example"];
const DEPENDENCIES: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
/// The keys of `[package]` that code can read, except for the name.
const PACKAGE_KEYS: [&str; 8] = [
    "version",
    "edition",
    "rust-version",
    "authors",
    "description",
    "homepage",
    "repository",
    "license",
];

/// A module of the crate's root.
#[derive(Debug, Clone, Default)]
pub struct Module {
    /// Its declaration, with its attributes: `#[cfg(unix)]\npub mod a;`. Paths start in the folder of the root file.
    pub code: String,
    /// What it takes to compile it, in any unit. The number of bytes of its files will do.
    pub size: u64,
    /// The modules that its code and its tests name, by index.
    pub uses: Vec<usize>,
}

/// Returns the source of the build script for some of the modules, by index, if they need one. The one of a slice is
/// given the source of a function, `fn crate_folder() -> PathBuf`. It has to have this function and call it once, and
/// finds there the folder that `CARGO_MANIFEST_DIR` is for the crate itself.
pub type BuildScript<'a> = dyn Fn(&[usize], Option<&str>) -> Option<String> + 'a;

/// A crate whose root file has modules and nothing else.
pub struct Crate<'a> {
    /// Its `Cargo.toml`.
    pub manifest: &'a Table,
    /// What the comment at the start of each file says.
    pub notice: &'a str,
    /// The inner attributes of the root file, without the `#![…]`.
    pub attributes: &'a [String],
    pub modules: &'a [Module],
    pub build_script: &'a BuildScript<'a>,
    /// The folder for the `Cargo.toml` of each slice, by its path from the folder of the crate.
    pub folder: &'a str,
}

/// One of the crates that a crate becomes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slice {
    /// The name of its package.
    pub name: String,
    /// The modules in it, by index.
    pub modules: Vec<usize>,
    /// Its files, by their paths from the folder of the crate.
    pub files: BTreeMap<String, String>,
}

/// Cuts a crate into at most `most` slices, the last of which is the crate itself.
pub fn slice(whole: &Crate, most: usize) -> Result<Vec<Slice>, String> {
    let parts = cut(whole.modules, most);
    let name = whole.name()?;
    let package = table(whole.manifest, "package");
    if package.is_some_and(|package| package.contains_key("links")) {
        return Err(format!(
            "{name} has package.links, which only one crate can have"
        ));
    }
    let library = table(whole.manifest, "lib");
    if library.and_then(|lib| lib.get("proc-macro")) == Some(&Value::Boolean(true)) {
        return Err(format!(
            "{name} is a procedural macro, which exports no modules"
        ));
    }
    let count = parts.len();
    let slices = parts.into_iter().enumerate().map(|(index, modules)| {
        let place = Place {
            whole,
            name,
            number: index + 1,
            count,
        };
        place.slice(modules)
    });
    Ok(slices.collect())
}

impl Crate<'_> {
    fn name(&self) -> Result<&str, String> {
        let name =
            table(self.manifest, "package").and_then(|package| package.get("name")?.as_str());
        name.ok_or_else(|| "the manifest has no package.name".to_string())
    }
}

/// Where a slice is among the others.
struct Place<'a> {
    whole: &'a Crate<'a>,
    /// The name of the crate.
    name: &'a str,
    /// The first is 1, and the last is the crate itself.
    number: usize,
    count: usize,
}

impl Place<'_> {
    fn is_crate(&self) -> bool {
        self.number == self.count
    }

    fn package(&self, number: usize) -> String {
        match number == self.count {
            true => self.name.to_string(),
            false => format!("{}-slice-{number}", self.name),
        }
    }

    /// A file of the crate, or the one beside it that this slice has in its place: `lib.rs` or `lib-1.rs`.
    fn file(&self, table_name: &str, key: &str, default: &str) -> String {
        let given =
            table(self.whole.manifest, table_name).and_then(|table| table.get(key)?.as_str());
        let file = given.unwrap_or(default);
        match file.strip_suffix(".rs").filter(|_| !self.is_crate()) {
            Some(start) => format!("{start}-{}.rs", self.number),
            None => file.to_string(),
        }
    }

    /// How many folders the `Cargo.toml` of a slice is below the crate's.
    fn depth(&self) -> usize {
        match self.is_crate() {
            true => 0,
            false => self.whole.folder.split('/').count() + 1,
        }
    }

    /// The path from this `Cargo.toml` to what the crate's calls `path`.
    fn reach(&self, path: &str) -> String {
        match Path::new(path).is_absolute() {
            true => path.to_string(),
            false => "../".repeat(self.depth()) + path,
        }
    }

    fn slice(&self, modules: Vec<usize>) -> Slice {
        let library = self.file("lib", "path", "src/lib.rs");
        let script_file = self.file("package", "build", "build.rs");
        let script = match self.is_crate() {
            true => (self.whole.build_script)(&modules, None),
            false => Some(self.script(&modules, &script_file)),
        };
        let build = script.as_ref().map(|_| self.reach(&script_file));
        let manifest = self.manifest(&self.reach(&library), build);
        let notice = self.whole.notice;
        let manifest = format!("# {notice}\n{manifest}");
        let manifest_file = match self.is_crate() {
            true => "Cargo.toml".to_string(),
            false => format!("{}/{}/Cargo.toml", self.whole.folder, self.number),
        };
        let mut files = BTreeMap::from([
            (manifest_file, manifest),
            (library, self.root_file(&modules)),
        ]);
        files.extend(script.map(|text| (script_file, text)));
        Slice {
            name: self.package(self.number),
            modules,
            files,
        }
    }

    /// The build script of a slice. Each has one, because only that can say what `CARGO_MANIFEST_DIR` is.
    fn script(&self, modules: &[usize], file: &str) -> String {
        let up = self.depth();
        let name = self.name;
        let crate_folder = format!(
            r#"/// The folder of the crate that this is a slice of. What Cargo tells its code, it tells about that crate.
fn crate_folder() -> std::path::PathBuf {{
    let folder = std::env::var_os("CARGO_MANIFEST_DIR").unwrap();
    let folder = std::path::Path::new(&folder).ancestors().nth({up}).unwrap();
    let shown = folder.display();
    println!("cargo::rustc-env=CARGO_MANIFEST_DIR={{shown}}");
    println!("cargo::rustc-env=CARGO_MANIFEST_PATH={{shown}}/Cargo.toml");
    println!("cargo::rustc-env=CARGO_PKG_NAME={name}");
    println!("cargo::rerun-if-changed={{shown}}/{file}");
    folder.to_path_buf()
}}
"#
        );
        let script = (self.whole.build_script)(modules, Some(&crate_folder));
        script.unwrap_or_else(|| {
            let notice = self.whole.notice;
            format!("// {notice}\n{crate_folder}\nfn main() {{\n    crate_folder();\n}}\n")
        })
    }

    fn root_file(&self, modules: &[usize]) -> String {
        let mut out = format!("// {}\n", self.whole.notice);
        for attribute in self.whole.attributes {
            out.push_str(&format!("#![{attribute}]\n"));
        }
        if self.number > 1 {
            // The features that are on can leave the earlier slices empty.
            let earlier = EARLIER.replace('-', "_");
            out.push_str(&format!(
                "\n#[allow(unused_imports)]\npub use {earlier}::*;\n"
            ));
        }
        for index in modules {
            // The blank line keeps rustfmt from reordering them.
            let code = self.whole.modules[*index].code.trim();
            out.push_str(&format!("\n{code}\n"));
        }
        out
    }

    fn manifest(&self, library: &str, build: Option<String>) -> Table {
        let mut out = self.whole.manifest.clone();
        let mut package = table(&out, "package").cloned().unwrap_or_default();
        let mut lib = table(&out, "lib").cloned().unwrap_or_default();
        if !self.is_crate() {
            out.retain(|key, _| !PROGRAMS.contains(&key));
            package.retain(|key, _| PACKAGE_KEYS.contains(&key));
            package.insert("name".into(), self.package(self.number).into());
            package.insert("publish".into(), false.into());
            // With the same name, its code is in the same place for a log, a type's name and a documentation test.
            let name = lib.get("name").and_then(Value::as_str);
            let name = name.map_or_else(|| self.name.replace('-', "_"), str::to_owned);
            lib.insert("name".into(), name.into());
            lib.remove("crate-type");
        }
        // Without `false`, Cargo looks for a `build.rs`.
        package.insert("build".into(), build.map_or(false.into(), Value::from));
        lib.insert("path".into(), library.into());

        let mut features = features(&out);
        if self.number > 1 {
            for (name, list) in &mut features {
                if let Value::Array(list) = list {
                    list.push(format!("{EARLIER}/{name}").into());
                }
            }
        }
        if !self.is_crate() {
            self.move_paths(&mut out);
            let targets = out.get_mut("target").and_then(Value::as_table_mut);
            let targets = targets.into_iter().flatten();
            for tables in targets.filter_map(|(_, tables)| tables.as_table_mut()) {
                self.move_paths(tables);
            }
        }
        if self.number > 1 {
            let before = self.number - 1;
            let path = match self.is_crate() {
                true => format!("{}/{before}", self.whole.folder),
                false => format!("../{before}"),
            };
            let entry = Table::from_iter([
                ("package".to_string(), Value::from(self.package(before))),
                ("path".to_string(), path.into()),
                ("default-features".to_string(), false.into()),
            ]);
            let dependencies = out.entry("dependencies");
            let dependencies = dependencies.or_insert_with(|| Table::new().into());
            if let Value::Table(dependencies) = dependencies {
                dependencies.insert(EARLIER.into(), entry.into());
            }
        }
        if self.count > 1 {
            allow_unused_dependencies(&mut out);
        }
        out.insert("package".into(), package.into());
        out.insert("lib".into(), lib.into());
        out.insert("features".into(), features.into());
        out
    }

    /// Makes the paths of dependencies start in the folder of this `Cargo.toml`.
    fn move_paths(&self, tables: &mut Table) {
        let kinds = tables.iter_mut();
        let kinds = kinds.filter(|(kind, _)| DEPENDENCIES.contains(&kind.as_str()));
        let entries = kinds.filter_map(|(_, entries)| entries.as_table_mut());
        for (key, entry) in entries.flatten() {
            let Some(entry) = entry.as_table_mut() else {
                continue;
            };
            let Some(path) = entry.get("path").and_then(Value::as_str) else {
                continue;
            };
            let package = entry.get("package").and_then(Value::as_str);
            // A crate can depend on itself, to turn on features for its tests.
            if package.unwrap_or(key) == self.name {
                entry.insert("package".into(), self.package(self.number).into());
                entry.insert("path".into(), ".".into());
            } else {
                let path = self.reach(path);
                entry.insert("path".into(), path.into());
            }
        }
    }
}

fn table<'a>(manifest: &'a Table, key: &str) -> Option<&'a Table> {
    manifest.get(key).and_then(Value::as_table)
}

/// Each slice has all dependencies of the crate, and Cargo reports those that the modules in it do not use. A crate
/// with the lints of its workspace can have none of its own.
fn allow_unused_dependencies(manifest: &mut Table) {
    let lints = manifest.entry("lints").or_insert(Table::new().into());
    let Some(lints) = lints
        .as_table_mut()
        .filter(|l| !l.contains_key("workspace"))
    else {
        return;
    };
    let cargo = lints.entry("cargo").or_insert(Table::new().into());
    if let Some(cargo) = cargo.as_table_mut() {
        cargo.insert("unused_dependencies".into(), "allow".into());
    }
}

/// What each feature turns on. Cargo makes one of each optional dependency that none names with `dep:`; the slices
/// have to pass these on too, so here they are written out.
fn features(manifest: &Table) -> Table {
    let mut out = table(manifest, "features").cloned().unwrap_or_default();
    let targets = table(manifest, "target").into_iter().flatten();
    let targets = targets.filter_map(|(_, target)| target.as_table());
    let mut optional: Vec<&String> = Vec::new();
    for tables in std::iter::once(manifest).chain(targets) {
        for kind in ["dependencies", "build-dependencies"] {
            for (name, entry) in table(tables, kind).into_iter().flatten() {
                let entry = entry.as_table().and_then(|entry| entry.get("optional"));
                if entry == Some(&Value::Boolean(true)) {
                    optional.push(name);
                }
            }
        }
    }
    let named: Vec<String> = out
        .iter()
        .filter_map(|(_, list)| list.as_array())
        .flatten()
        .filter_map(|item| Some(item.as_str()?.strip_prefix("dep:")?.to_string()))
        .collect();
    for name in optional {
        if !named.contains(name) && !out.contains_key(name) {
            let list = vec![Value::from(format!("dep:{name}"))];
            out.insert(name.clone(), list.into());
        }
    }
    out
}
