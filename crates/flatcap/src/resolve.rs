//! Name-resolution errors that are visible without compiling: an undeclared external crate, a
//! `crate::` path to nothing, a `mod` with no file, and dependency declarations Cargo refuses.
//!
//! These rules never guess. Whenever something could supply a name that the syntax tree does not
//! show (a glob import from a registry crate, a macro that mentions the name, a file that does not
//! parse), they stay silent.

use crate::paths::*;
use crate::resolve_cargo::{ignored, workspace_root, DepKind, Package, TargetKind, Workspace};
pub use crate::resolve_cfg::Platform;
use crate::resolve_cfg::{Cfg, Env};
use crate::resolve_facts::{extract, Facts, Ref, RefKind, Scope};
use crate::rust::normalize_crate_lib_name;
use crate::{Finding, LineIndex};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const UNDECLARED_CRATES: &str = "no-undeclared-rust-crates";
pub const UNRESOLVED_PATHS: &str = "no-unresolved-rust-paths";
pub const MISSING_MODULES: &str = "no-missing-rust-modules";
pub const UNRESOLVED_DEPENDENCIES: &str = "no-unresolved-rust-dependencies";

pub const RULES: [&str; 4] = [
    UNDECLARED_CRATES,
    UNRESOLVED_PATHS,
    MISSING_MODULES,
    UNRESOLVED_DEPENDENCIES,
];

/// Path roots that are never an external crate from Cargo.toml.
const NEVER_CRATES: [&str; 29] = [
    "std",
    "core",
    "alloc",
    "proc_macro",
    "test",
    "crate",
    "self",
    "super",
    "Self",
    "_",
    "bool",
    "char",
    "str",
    "u8",
    "u16",
    "u32",
    "u64",
    "u128",
    "usize",
    "i8",
    "i16",
    "i32",
    "i64",
    "i128",
    "isize",
    "f16",
    "f32",
    "f64",
    "f128",
];

/// One module of one target: a scope of a parsed file, placed in the target's module tree.
struct Module {
    file: PathBuf,
    facts: Arc<Facts>,
    scope: usize,
    /// Accumulated from the crate root down.
    cfg: Cfg,
    parent: Option<usize>,
    children: HashMap<String, Vec<usize>>,
}

impl Module {
    fn scope(&self) -> &Scope {
        &self.facts.scopes[self.scope]
    }
}

struct MissingModule {
    file: PathBuf,
    span: Range<usize>,
    message: String,
}

/// The module tree of one compilation target.
struct Unit {
    package: usize,
    kind: TargetKind,
    tests: bool,
    modules: Vec<Module>,
    missing: Vec<MissingModule>,
}

/// Which compilations to answer for. The default is all of them: every platform, tests included.
pub struct Options {
    /// Leave out code that only other platforms compile. Build scripts always run on the host.
    pub platform: Option<Platform>,
    /// Include test, bench and example targets, and `#[cfg(test)]` code.
    pub tests: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            platform: None,
            tests: true,
        }
    }
}

fn display_relative(from: &Path, to: &Path) -> String {
    relative(from, to)
}

/// A file to load as a module, with where its own child modules are looked up.
struct Load {
    path: PathBuf,
    /// Crate roots, `mod.rs` and `#[path]` files keep their children beside them.
    owns_directory: bool,
    cfg: Cfg,
    parent: Option<usize>,
    name: String,
}

fn build_unit(
    package_index: usize,
    package: &Package,
    kind: TargetKind,
    root: &Path,
    workspace: &Workspace,
    options: &Options,
) -> Unit {
    let env = Env {
        features: &package.features,
        platform: options
            .platform
            .as_ref()
            .filter(|_| kind != TargetKind::Build),
    };
    let mut unit = Unit {
        package: package_index,
        kind,
        tests: options.tests,
        modules: Vec::new(),
        missing: Vec::new(),
    };
    let mut parsed: HashMap<PathBuf, Arc<Facts>> = HashMap::new();
    let mut level = vec![Load {
        path: root.to_path_buf(),
        owns_directory: true,
        cfg: Cfg::Live,
        parent: None,
        name: String::new(),
    }];
    let mut depth = 0;
    while !level.is_empty() && depth < 64 {
        depth += 1;
        let fresh: Vec<PathBuf> = level
            .iter()
            .map(|load| load.path.clone())
            .filter(|path| !parsed.contains_key(path))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let extracted: Vec<(PathBuf, Arc<Facts>)> = fresh
            .into_par_iter()
            .map(|path| {
                let facts = Arc::new(extract(&path, env));
                (path, facts)
            })
            .collect();
        parsed.extend(extracted);

        let mut next = Vec::new();
        for load in level {
            let facts = parsed[&load.path].clone();
            // (scope, module index of its parent, name, cfg, directory for `mod x;`, directory for `#[path]`)
            let file_dir = load.path.parent().unwrap_or(Path::new("/")).to_path_buf();
            let child_dir = if load.owns_directory {
                file_dir.clone()
            } else {
                file_dir.join(load.path.file_stem().unwrap_or_default())
            };
            let mut scopes = vec![(
                0usize,
                load.parent,
                load.name.clone(),
                load.cfg.and(facts.cfg),
                child_dir,
                file_dir.clone(),
            )];
            while let Some((scope, parent, name, cfg, dir, path_dir)) = scopes.pop() {
                let index = unit.modules.len();
                unit.modules.push(Module {
                    file: load.path.clone(),
                    facts: facts.clone(),
                    scope,
                    cfg,
                    parent,
                    children: HashMap::new(),
                });
                if let Some(parent) = parent {
                    unit.modules[parent]
                        .children
                        .entry(name)
                        .or_default()
                        .push(index);
                }
                if cfg == Cfg::Dead {
                    continue;
                }
                for decl in &facts.scopes[scope].mods {
                    let cfg = cfg.and(decl.cfg);
                    if let Some(body) = decl.body {
                        let inner = match &decl.path {
                            Some(path) => normalize(&path_dir.join(path)),
                            None => dir.join(&decl.name),
                        };
                        scopes.push((
                            body,
                            Some(index),
                            decl.name.clone(),
                            cfg,
                            inner.clone(),
                            inner,
                        ));
                        continue;
                    }
                    if !compiles(kind, cfg, options.tests) {
                        continue;
                    }
                    let mut candidates: Vec<(PathBuf, bool)> = Vec::new();
                    if let Some(path) = &decl.path {
                        candidates.push((normalize(&path_dir.join(path)), true));
                    } else {
                        for path in &decl.conditional_paths {
                            candidates.push((normalize(&path_dir.join(path)), true));
                        }
                        candidates.push((dir.join(format!("{}.rs", decl.name)), false));
                        candidates.push((dir.join(&decl.name).join("mod.rs"), true));
                    }
                    let mut found = false;
                    for (path, owns_directory) in &candidates {
                        if !is_file(path) {
                            continue;
                        }
                        found = true;
                        next.push(Load {
                            path: path.clone(),
                            owns_directory: *owns_directory,
                            cfg,
                            parent: Some(index),
                            name: decl.name.clone(),
                        });
                        if decl.conditional_paths.is_empty() {
                            break;
                        }
                    }
                    if !found
                        && decl.conditional_paths.is_empty()
                        && !candidates
                            .iter()
                            .any(|(path, _)| ignored(&workspace.root, path))
                    {
                        let expected: Vec<String> = candidates
                            .iter()
                            .map(|(path, _)| display_relative(&package.dir, path))
                            .collect();
                        unit.missing.push(MissingModule {
                            file: load.path.clone(),
                            span: decl.span.clone(),
                            message: format!(
                                "`mod {};` has no file in {}: expected {}.",
                                decl.name,
                                package.name,
                                expected.join(" or ")
                            ),
                        });
                    }
                }
            }
        }
        level = next;
    }
    unit
}

/// What a path in a glob import points at.
enum Target {
    Module(usize, usize),
    Enum(Vec<String>),
    Std,
    Unknown,
}

/// Whether a name can be found in a module without the extern prelude.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lookup {
    Absent,
    Declared,
    /// Something here could declare it that the syntax tree does not show.
    Unknowable,
}

#[derive(Clone, Copy, PartialEq)]
enum Question {
    /// Could a local name hide the external crate `name`?
    Shadow,
    /// Is `crate::name` declared at the crate root?
    CrateRoot,
}

struct Resolver<'a> {
    workspace: &'a Workspace,
    units: &'a [Unit],
    /// Package directory to the unit of its library.
    libraries: HashMap<&'a Path, usize>,
}

fn starts_uppercase(name: &str) -> bool {
    name.chars().next().is_some_and(char::is_uppercase)
}

impl<'a> Resolver<'a> {
    fn package(&self, unit: usize) -> &'a Package {
        &self.workspace.packages[self.units[unit].package]
    }

    /// The library unit that the extern name `name` refers to from `unit`, when it is a local package.
    fn extern_library(&self, unit: usize, name: &str) -> Option<usize> {
        let package = self.package(unit);
        if normalize_crate_lib_name(&package.lib_name) == name
            && self.units[unit].kind != TargetKind::Lib
        {
            return self.libraries.get(package.dir.as_path()).copied();
        }
        for dep in &package.deps {
            let Some(dir) = &dep.dir else { continue };
            let Some(&library) = self.libraries.get(dir.as_path()) else {
                continue;
            };
            let written = if dep.renamed {
                normalize_crate_lib_name(&dep.key)
            } else {
                normalize_crate_lib_name(&self.package(library).lib_name)
            };
            if written == name {
                return Some(library);
            }
        }
        None
    }

    fn resolve_path(
        &self,
        unit: usize,
        module: usize,
        path: &[String],
        leading: bool,
        depth: usize,
    ) -> Vec<Target> {
        if depth > 24 {
            return vec![Target::Unknown];
        }
        let Some((first, rest)) = path.split_first() else {
            return vec![Target::Module(unit, module)];
        };
        let modules = &self.units[unit].modules;
        let external = |name: &str| -> Vec<Target> {
            match self.extern_library(unit, name) {
                Some(library) => vec![Target::Module(library, 0)],
                None if matches!(name, "std" | "core" | "alloc") => vec![Target::Std],
                None => vec![Target::Unknown],
            }
        };
        let start: Vec<Target> = if leading {
            external(first)
        } else {
            match first.as_str() {
                "crate" => vec![Target::Module(unit, 0)],
                "self" => vec![Target::Module(unit, module)],
                "super" => match modules[module].parent {
                    Some(parent) => vec![Target::Module(unit, parent)],
                    None => vec![Target::Unknown],
                },
                name => {
                    let local = self.member(unit, module, name, depth + 1);
                    if local.is_empty() {
                        external(name)
                    } else {
                        local
                    }
                }
            }
        };
        self.walk(start, rest, depth + 1)
    }

    fn walk(&self, start: Vec<Target>, rest: &[String], depth: usize) -> Vec<Target> {
        let mut current = start;
        for segment in rest {
            let mut next = Vec::new();
            for target in current {
                match target {
                    Target::Module(unit, module) => {
                        if segment == "super" {
                            match self.units[unit].modules[module].parent {
                                Some(parent) => next.push(Target::Module(unit, parent)),
                                None => next.push(Target::Unknown),
                            }
                        } else if segment == "self" {
                            next.push(Target::Module(unit, module));
                        } else {
                            let found = self.member(unit, module, segment, depth + 1);
                            if found.is_empty() {
                                next.push(Target::Unknown);
                            } else {
                                next.extend(found);
                            }
                        }
                    }
                    Target::Std => next.push(Target::Std),
                    Target::Enum(_) | Target::Unknown => next.push(Target::Unknown),
                }
            }
            current = next;
            if current.len() > 64 {
                return vec![Target::Unknown];
            }
        }
        current
    }

    /// What `name` means as a member of a module: a child module, an enum, an import or a glob match.
    fn member(&self, unit: usize, module: usize, name: &str, depth: usize) -> Vec<Target> {
        if depth > 24 {
            return vec![Target::Unknown];
        }
        let node = &self.units[unit].modules[module];
        if let Some(children) = node.children.get(name) {
            return children.iter().map(|c| Target::Module(unit, *c)).collect();
        }
        let scope = node.scope();
        let mut out = Vec::new();
        for (enum_name, variants) in &scope.enums {
            if enum_name == name {
                out.push(Target::Enum(variants.clone()));
            }
        }
        for import in &scope.imports {
            if import.name == name {
                if import.path.first().map(String::as_str) == Some(name) {
                    // `use name;` or `use name::{self}`: the extern prelude supplies it.
                    if import.path.len() == 1 {
                        match self.extern_library(unit, name) {
                            Some(library) => out.push(Target::Module(library, 0)),
                            None => out.push(Target::Unknown),
                        }
                        continue;
                    }
                }
                out.extend(self.resolve_path(
                    unit,
                    module,
                    &import.path,
                    import.leading,
                    depth + 1,
                ));
            }
        }
        if out.is_empty() {
            for glob in &scope.globs {
                if glob.path.first().map(String::as_str) == Some(name) {
                    continue;
                }
                for target in self.resolve_path(unit, module, &glob.path, glob.leading, depth + 1) {
                    if let Target::Module(u, m) = target {
                        if (u, m) != (unit, module) {
                            out.extend(self.member(u, m, name, depth + 6));
                        }
                    }
                }
            }
            out.retain(|t| !matches!(t, Target::Unknown));
        }
        out
    }

    fn lookup(
        &self,
        unit: usize,
        module: usize,
        name: &str,
        question: Question,
        public_only: bool,
        visited: &mut HashSet<(usize, usize)>,
    ) -> Lookup {
        if !visited.insert((unit, module)) {
            return Lookup::Absent;
        }
        let node = &self.units[unit].modules[module];
        if !node.facts.parsed {
            return Lookup::Unknowable;
        }
        let scope = node.scope();
        let declared = scope.names.iter().any(|def| {
            def.name == name
                && (!public_only || def.public)
                && if question == Question::CrateRoot {
                    !(def.from_root_itself && module == 0)
                } else {
                    def.origin.as_deref() != Some(name)
                }
        });
        if declared {
            return Lookup::Declared;
        }
        for call in &scope.macro_calls {
            if call.name.starts_with("include")
                || call.name.starts_with("cfg_")
                || ["use", "mod", "include", name]
                    .iter()
                    .any(|i| call.idents.contains(*i))
            {
                return Lookup::Unknowable;
            }
            let builds_names = self.units[unit].modules.iter().any(|m| {
                m.scope().macro_defs.iter().any(|def| {
                    def.name == call.name
                        && [name, "paste", "include", "use", "mod"]
                            .iter()
                            .any(|i| def.idents.contains(*i))
                })
            });
            if builds_names {
                return Lookup::Unknowable;
            }
            // A macro can name what it declares however it likes; only a lowercase module-like name
            // that it never mentions is safe to call absent.
            if question == Question::CrateRoot && (starts_uppercase(name) || name.starts_with('_'))
            {
                return Lookup::Unknowable;
            }
        }
        if question == Question::CrateRoot && !scope.attributed.is_empty() {
            if starts_uppercase(name) || name.starts_with('_') {
                return Lookup::Unknowable;
            }
            if scope.attributed.iter().any(|idents| idents.contains(name)) {
                return Lookup::Unknowable;
            }
        }
        for glob in &scope.globs {
            if public_only && !glob.public {
                continue;
            }
            // `use name::*` cannot be what makes `name` itself resolvable.
            if !glob.leading && glob.path.first().map(String::as_str) == Some(name) {
                continue;
            }
            let last = glob.path.last().map(String::as_str).unwrap_or("");
            for target in self.resolve_path(unit, module, &glob.path, glob.leading, 0) {
                let found = match target {
                    Target::Module(u, m) => {
                        let outside = public_only
                            || self.units[u].package != self.units[unit].package
                            || (u != unit);
                        self.lookup(u, m, name, question, outside, visited)
                    }
                    Target::Enum(variants) => {
                        if variants.iter().any(|v| v == name) {
                            Lookup::Declared
                        } else {
                            Lookup::Absent
                        }
                    }
                    Target::Std => {
                        if last == "prelude"
                            || last == "v1"
                            || last.starts_with("rust_20")
                            || starts_uppercase(last)
                        {
                            Lookup::Absent
                        } else {
                            Lookup::Unknowable
                        }
                    }
                    // An unknown glob of an enum or other type only brings in capitalised names.
                    Target::Unknown => {
                        if starts_uppercase(last) && !starts_uppercase(name) {
                            Lookup::Absent
                        } else {
                            Lookup::Unknowable
                        }
                    }
                };
                if found != Lookup::Absent {
                    return found;
                }
            }
        }
        Lookup::Absent
    }

    fn check(&self, unit_index: usize) -> Vec<Raw> {
        let unit = &self.units[unit_index];
        let package = self.package(unit_index);
        let mut out = Vec::new();
        for missing in &unit.missing {
            out.push(Raw {
                file: missing.file.clone(),
                rule: MISSING_MODULES,
                message_id: "missingModuleFile",
                message: missing.message.clone(),
                span: missing.span.clone(),
            });
        }

        let Some(root) = unit.modules.first() else {
            return out;
        };
        let exported_macros: HashSet<&str> = unit
            .modules
            .iter()
            .flat_map(|m| m.scope().macro_defs.iter())
            .filter(|def| def.exported)
            .map(|def| def.name.as_str())
            .collect();
        let root_aliases: HashSet<&str> = root
            .scope()
            .extern_aliases
            .iter()
            .map(String::as_str)
            .collect();
        let local_macros: HashSet<&str> = unit
            .modules
            .iter()
            .flat_map(|m| m.scope().macro_defs.iter())
            .map(|def| def.name.as_str())
            .collect();
        let rustc_private = root.facts.rustc_private;
        let manifest = display_relative(&self.workspace.root, &package.manifest);
        let mut names = DependencyNames::new(self.workspace, package);

        for (index, module) in unit.modules.iter().enumerate() {
            if !compiles(unit.kind, module.cfg, unit.tests) || !module.facts.parsed {
                continue;
            }
            for reference in &module.scope().refs {
                let cfg = module.cfg.and(reference.cfg);
                if !compiles(unit.kind, cfg, unit.tests) {
                    continue;
                }
                let name = reference.name.as_str();
                match reference.kind {
                    RefKind::CratePath => {
                        if matches!(name, "self" | "super" | "crate" | "_")
                            || exported_macros.contains(name)
                        {
                            continue;
                        }
                        let found = self.lookup(
                            unit_index,
                            0,
                            name,
                            Question::CrateRoot,
                            false,
                            &mut HashSet::new(),
                        );
                        if found != Lookup::Absent {
                            continue;
                        }
                        out.push(Raw {
                            file: module.file.clone(),
                            rule: UNRESOLVED_PATHS,
                            message_id: "unresolvedCratePath",
                            message: format!(
                                "`crate::{name}` does not exist: the crate root of {} ({}) declares nothing named `{name}`.",
                                package.name,
                                display_relative(&package.dir, &root.file)
                            ),
                            span: reference.span.clone(),
                        });
                    }
                    RefKind::Root => {
                        if package.edition_2015
                            || NEVER_CRATES.contains(&name)
                            // rustc's own dependencies come from the sysroot.
                            || rustc_private
                        {
                            continue;
                        }
                        let Some(crate_name) = names.known(name) else {
                            continue;
                        };
                        if names.allowed(unit.kind, cfg, name) {
                            continue;
                        }
                        if !reference.external {
                            if root_aliases.contains(name) || local_macros.contains(name) {
                                continue;
                            }
                            let found = self.lookup(
                                unit_index,
                                index,
                                name,
                                Question::Shadow,
                                false,
                                &mut HashSet::new(),
                            );
                            if found != Lookup::Absent {
                                continue;
                            }
                        } else if declared_extern_alias(unit, index, reference) {
                            continue;
                        }
                        out.push(names.finding(
                            unit.kind,
                            module,
                            reference,
                            &crate_name,
                            &manifest,
                        ));
                    }
                }
            }
        }
        out
    }
}

/// Cargo never compiles a build script with `--test`, so its `#[cfg(test)]` code is dead.
fn compiles(kind: TargetKind, cfg: Cfg, tests: bool) -> bool {
    cfg == Cfg::Live || (cfg == Cfg::Test && tests && kind != TargetKind::Build)
}

/// `extern crate real as alias;` makes `::alias` valid at the crate root.
fn declared_extern_alias(unit: &Unit, _module: usize, reference: &Ref) -> bool {
    unit.modules.first().is_some_and(|root| {
        root.scope().names.iter().any(|def| {
            def.name == reference.name
                && def
                    .origin
                    .as_deref()
                    .is_some_and(|origin| origin != def.name)
                && root.scope().extern_aliases.contains(&def.name)
        })
    })
}

/// The crate names one package can and cannot write.
struct DependencyNames<'a> {
    workspace: &'a Workspace,
    package: &'a Package,
    cache: HashMap<usize, (Vec<String>, bool)>,
}

impl<'a> DependencyNames<'a> {
    fn new(workspace: &'a Workspace, package: &'a Package) -> Self {
        DependencyNames {
            workspace,
            package,
            cache: HashMap::new(),
        }
    }

    /// The package behind `name`, when a crate of that name exists at all.
    fn known(&self, name: &str) -> Option<String> {
        if let Some(member) = self
            .workspace
            .packages
            .iter()
            .find(|p| normalize_crate_lib_name(&p.lib_name) == name)
        {
            return Some(member.name.clone());
        }
        self.workspace.locked.get(name).cloned()
    }

    fn declares(&mut self, kind: DepKind, name: &str) -> bool {
        for (index, dep) in self.package.deps.iter().enumerate() {
            if dep.kind != kind {
                continue;
            }
            if normalize_crate_lib_name(&dep.key) == name && dep.dir.is_none() {
                return true;
            }
            let (names, verified) = self
                .cache
                .entry(index)
                .or_insert_with(|| self.workspace.extern_names(dep));
            if names.iter().any(|n| n == name) {
                return true;
            }
            let package = normalize_crate_lib_name(&dep.package);
            if !*verified
                && (package.starts_with(&format!("{name}_"))
                    || package.ends_with(&format!("_{name}")))
            {
                return true;
            }
        }
        false
    }

    fn allowed(&mut self, target: TargetKind, cfg: Cfg, name: &str) -> bool {
        if target == TargetKind::Build {
            return self.declares(DepKind::Build, name);
        }
        if target != TargetKind::Lib && normalize_crate_lib_name(&self.package.lib_name) == name {
            return true;
        }
        if self.declares(DepKind::Normal, name) {
            return true;
        }
        let dev = cfg == Cfg::Test
            || matches!(
                target,
                TargetKind::Test | TargetKind::Bench | TargetKind::Example
            );
        dev && self.declares(DepKind::Dev, name)
    }

    fn finding(
        &mut self,
        target: TargetKind,
        module: &Module,
        reference: &Ref,
        crate_name: &str,
        manifest: &str,
    ) -> Raw {
        let name = reference.name.as_str();
        let package = self.package.name.clone();
        let (message_id, message) = if target == TargetKind::Build {
            (
                "undeclaredBuildCrate",
                format!("`{name}` is not a build dependency of {package}, so its build script cannot use it: add {crate_name} to [build-dependencies] in {manifest}."),
            )
        } else if self.declares(DepKind::Dev, name) {
            (
                "devOnlyCrate",
                format!("`{name}` is only a dev-dependency of {package}, so code outside tests cannot use it: move {crate_name} to [dependencies] in {manifest}."),
            )
        } else if self.declares(DepKind::Build, name) {
            (
                "buildOnlyCrate",
                format!("`{name}` is only a build dependency of {package}: add {crate_name} to [dependencies] in {manifest}."),
            )
        } else if normalize_crate_lib_name(&self.package.lib_name) == name {
            (
                "ownCrateName",
                format!("`{name}` is this library's own name, which it cannot use in its paths: write `crate` instead."),
            )
        } else {
            let table = if matches!(
                target,
                TargetKind::Test | TargetKind::Bench | TargetKind::Example
            ) || module.cfg.and(reference.cfg) == Cfg::Test
            {
                "[dev-dependencies]"
            } else {
                "[dependencies]"
            };
            (
                "undeclaredCrate",
                format!("`{name}` is a crate that {package} does not depend on: add {crate_name} to {table} in {manifest}."),
            )
        };
        Raw {
            file: module.file.clone(),
            rule: UNDECLARED_CRATES,
            message_id,
            message,
            span: reference.span.clone(),
        }
    }
}

struct Raw {
    file: PathBuf,
    rule: &'static str,
    message_id: &'static str,
    message: String,
    span: Range<usize>,
}

fn check_workspace(
    root: &Path,
    scopes: &[PathBuf],
    options: &Options,
    out: &mut Vec<Raw>,
    crates: &mut usize,
    queue: &mut Vec<PathBuf>,
) {
    let workspace = Workspace::load(root);
    queue.extend(workspace.standalone.iter().cloned());
    let in_scope = |path: &Path| {
        scopes
            .iter()
            .any(|scope| inside(scope, path) || scope == path)
    };
    let wanted: Vec<bool> = workspace
        .packages
        .iter()
        .map(|package| {
            // A generated manifest is apart from the package its code is in.
            let mut dirs = vec![package.dir.as_path()];
            dirs.extend(package.targets.iter().filter_map(|t| t.root.parent()));
            dirs.iter()
                .any(|dir| in_scope(dir) || scopes.iter().any(|scope| inside(dir, scope)))
        })
        .collect();
    let targets: Vec<(usize, TargetKind, &Path)> = workspace
        .packages
        .iter()
        .enumerate()
        .flat_map(|(index, package)| {
            let wanted = wanted[index];
            package
                .targets
                .iter()
                // Libraries outside the requested paths are still read: glob imports resolve into them.
                .filter(move |target| match target.kind {
                    TargetKind::Test | TargetKind::Bench | TargetKind::Example => {
                        wanted && options.tests
                    }
                    kind => wanted || kind == TargetKind::Lib,
                })
                .map(move |target| (index, target.kind, target.root.as_path()))
        })
        .collect();
    let units: Vec<Unit> = targets
        .par_iter()
        .map(|(index, kind, path)| {
            build_unit(
                *index,
                &workspace.packages[*index],
                *kind,
                path,
                &workspace,
                options,
            )
        })
        .collect();
    let resolver = Resolver {
        workspace: &workspace,
        units: &units,
        libraries: units
            .iter()
            .enumerate()
            .filter(|(_, unit)| unit.kind == TargetKind::Lib)
            .map(|(index, unit)| (workspace.packages[unit.package].dir.as_path(), index))
            .collect(),
    };
    let found: Vec<Raw> = (0..units.len())
        .into_par_iter()
        .filter(|index| wanted[units[*index].package])
        .flat_map_iter(|index| resolver.check(index))
        .collect();
    out.extend(found);
    *crates += wanted.iter().filter(|w| **w).count();
    for problem in &workspace.problems {
        let owner = problem.file.parent().unwrap_or(root);
        if in_scope(owner) || scopes.iter().any(|scope| scope == &problem.file) {
            out.push(Raw {
                file: problem.file.clone(),
                rule: UNRESOLVED_DEPENDENCIES,
                message_id: problem.message_id,
                message: problem.message.clone(),
                span: problem.span.clone(),
            });
        }
    }
}

pub struct Report {
    pub findings: Vec<Finding>,
    pub crates: usize,
}

/// Runs the Rust resolution rules over the Cargo workspaces that contain `roots`, reporting on the
/// crates inside them. A `root` that is a file other than a `.rs` file or a Cargo.toml selects nothing.
pub fn check(roots: &[PathBuf], options: &Options) -> Report {
    let mut workspaces: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for root in roots {
        let start = if is_dir(root) {
            root.as_path()
        } else if root.extension().is_some_and(|e| e == "rs") || file_name(root) == "Cargo.toml" {
            match root.parent() {
                Some(parent) => parent,
                None => continue,
            }
        } else {
            continue;
        };
        let Some(workspace) = workspace_root(start) else {
            continue;
        };
        workspaces.entry(workspace).or_default().push(root.clone());
    }

    let run = || {
        let mut raw = Vec::new();
        let mut crates = 0;
        let mut seen: HashSet<PathBuf> = HashSet::new();
        let mut queue: Vec<(PathBuf, Vec<PathBuf>)> = workspaces.into_iter().collect();
        while let Some((root, scopes)) = queue.pop() {
            if !seen.insert(root.clone()) {
                continue;
            }
            let mut standalone = Vec::new();
            check_workspace(
                &root,
                &scopes,
                options,
                &mut raw,
                &mut crates,
                &mut standalone,
            );
            for dir in standalone {
                if scopes
                    .iter()
                    .any(|scope| inside(scope, &dir) || inside(&dir, scope))
                {
                    queue.push((dir, scopes.clone()));
                }
            }
        }
        (raw, crates)
    };
    // syn's parser recurses with the source's nesting, so give it more than a worker's default stack.
    let (raw, crates) = match rayon::ThreadPoolBuilder::new().stack_size(64 << 20).build() {
        Ok(pool) => pool.install(run),
        Err(_) => run(),
    };

    // One finding per file, rule and message, at its first occurrence: a file shared by several
    // targets, or a crate name used fifty times, is still one thing to fix.
    let mut first: BTreeMap<(PathBuf, &'static str, String), Raw> = BTreeMap::new();
    for item in raw {
        let key = (item.file.clone(), item.rule, item.message.clone());
        match first.get(&key) {
            Some(existing) if existing.span.start <= item.span.start => {}
            _ => {
                first.insert(key, item);
            }
        }
    }
    let mut texts: HashMap<PathBuf, (String, LineIndex)> = HashMap::new();
    let findings = first
        .into_values()
        .map(|item| {
            let (text, index) = texts.entry(item.file.clone()).or_insert_with(|| {
                let text = std::fs::read_to_string(&item.file).unwrap_or_default();
                let index = LineIndex::new(&text);
                (text, index)
            });
            let (line, column) = index.position(text, item.span.start);
            let (end_line, end_column) = index.position(text, item.span.end);
            Finding {
                file: display(&item.file),
                rule_id: format!("flatcap/{}", item.rule),
                message_id: item.message_id.to_string(),
                message: item.message,
                line,
                column,
                end_line,
                end_column,
                start: item.span.start as u32,
                end: item.span.end as u32,
            }
        })
        .collect();
    Report { findings, crates }
}
