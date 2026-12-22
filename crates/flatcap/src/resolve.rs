//! Name-resolution errors that are visible without compiling: an undeclared external crate, a
//! `crate::` path to nothing, a `mod` with no file, and dependency declarations Cargo refuses.
//!
//! These rules never guess. Whenever something could supply a name that the syntax tree does not
//! show (a glob import from a registry crate, a macro that mentions the name, a file that does not
//! parse), they stay silent.
//!
//! They work in two passes. The first reads every target token by token (`resolve_scan.rs`) and drops
//! those that provably have nothing to report, which in a workspace that compiles is nearly all of them.
//! The second parses what is left with syn, and it alone decides what is a finding.

use crate::disk::{read_text, Disk};
use crate::paths::*;
use crate::resolve_cargo::{
    ignored, workspace_root, Dep, DepKind, DepKinds, Package, TargetKind, Workspace,
};
pub use crate::resolve_cfg::Platform;
use crate::resolve_cfg::{Cfg, Env};
use crate::resolve_facts::{extract, Facts, Ref, RefKind, Scope};
use crate::resolve_scan::{scan, Mod, Scan};
use crate::rust::normalize_crate_lib_name;
use crate::{Finding, LineIndex};
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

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
    modules: Vec<Module>,
    missing: Vec<MissingModule>,
}

/// One compilation target of the workspace, whose module tree is built when something asks for it.
struct Compilation<'a> {
    package: usize,
    kind: TargetKind,
    root: &'a Path,
    unit: OnceLock<Unit>,
}

/// Which compilations to answer for. The default is all of them: every platform, tests included.
pub struct Options {
    /// Leave out code that only other platforms compile. Build scripts always run on the host.
    pub platform: Option<Platform>,
    /// Include test, bench and example targets, and `#[cfg(test)]` code.
    pub tests: bool,
    /// Skip the first pass, which only saves time.
    pub parse_all: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            platform: None,
            tests: true,
            parse_all: false,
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

/// Builds a target's module tree. With `parallel`, its files are parsed on every thread.
fn build_unit(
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
        let read = |path: PathBuf| {
            let facts = Arc::new(extract(&path, env));
            (path, facts)
        };
        let extracted: Vec<(PathBuf, Arc<Facts>)> =
            fresh.into_par_iter().with_max_len(1).map(read).collect();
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
                        if !workspace.disk.is_file(path) {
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
                            .any(|(path, _)| ignored(workspace.disk, &workspace.root, path))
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
    workspace: &'a Workspace<'a>,
    compilations: &'a [Compilation<'a>],
    options: &'a Options,
    /// Package directory to the unit of its library.
    libraries: HashMap<&'a Path, usize>,
}

fn starts_uppercase(name: &str) -> bool {
    name.chars().next().is_some_and(char::is_uppercase)
}

impl<'a> Resolver<'a> {
    fn package(&self, unit: usize) -> &'a Package {
        &self.workspace.packages[self.compilations[unit].package]
    }

    /// A target's module tree, built on first use. It is built before the cell is entered: a thread that
    /// shares out work may pick up another target meanwhile, and that one may need this very tree. At
    /// worst two threads build the same one.
    fn unit(&self, unit: usize) -> &'a Unit {
        let compilation = &self.compilations[unit];
        if let Some(built) = compilation.unit.get() {
            return built;
        }
        let built = build_unit(
            self.package(unit),
            compilation.kind,
            compilation.root,
            self.workspace,
            self.options,
        );
        compilation.unit.get_or_init(|| built)
    }

    /// The library unit that the extern name `name` refers to from `unit`, when it is a local package.
    fn extern_library(&self, unit: usize, name: &str) -> Option<usize> {
        let package = self.package(unit);
        if normalize_crate_lib_name(&package.lib_name) == name
            && self.compilations[unit].kind != TargetKind::Lib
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
        let modules = &self.unit(unit).modules;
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
                            match self.unit(unit).modules[module].parent {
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
        let node = &self.unit(unit).modules[module];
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
        let node = &self.unit(unit).modules[module];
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
            let builds_names = self.unit(unit).modules.iter().any(|m| {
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
                            || self.compilations[u].package != self.compilations[unit].package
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
        let unit = self.unit(unit_index);
        let kind = self.compilations[unit_index].kind;
        let tests = self.options.tests;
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
            if !compiles(kind, module.cfg, tests) || !module.facts.parsed {
                continue;
            }
            for reference in &module.scope().refs {
                let cfg = module.cfg.and(reference.cfg);
                if !compiles(kind, cfg, tests) {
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
                        if names.allowed(kind, cfg, name) {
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
                        out.push(names.finding(kind, module, reference, &crate_name, &manifest));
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
    workspace: &'a Workspace<'a>,
    package: &'a Package,
    cache: HashMap<usize, (Vec<String>, bool)>,
}

impl<'a> DependencyNames<'a> {
    fn new(workspace: &'a Workspace<'a>, package: &'a Package) -> Self {
        DependencyNames {
            workspace,
            package,
            cache: HashMap::new(),
        }
    }

    /// The package behind `name`, when a crate of that name exists at all.
    fn known(&self, name: &str) -> Option<String> {
        self.workspace.crate_named(name).map(str::to_owned)
    }

    fn declares(&mut self, kind: DepKind, name: &str) -> bool {
        let of_kind = |dep: &Dep| dep.kind == kind;
        // The names in the manifest itself, before any that take reading other manifests.
        if self.package.deps.iter().any(|dep| {
            of_kind(dep) && dep.dir.is_none() && normalize_crate_lib_name(&dep.key) == name
        }) {
            return true;
        }
        for (index, dep) in self.package.deps.iter().enumerate() {
            if !of_kind(dep) {
                continue;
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

/// What the first pass needs to know about one package.
struct FirstPass<'a> {
    workspace: &'a Workspace<'a>,
    options: &'a Options,
    package: &'a Package,
    lib_name: String,
    /// The crate names its manifest declares.
    names: HashMap<String, DepKinds>,
}

/// A file the first pass follows.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Visit {
    path: PathBuf,
    owns_directory: bool,
    test: bool,
    /// Some builds leave it out, so what it exports cannot be relied on.
    conditional: bool,
}

/// What one file leaves open.
#[derive(Default)]
struct Open {
    /// Something in it may be a finding.
    suspect: bool,
    mods: Vec<Visit>,
    /// Names after `crate::` that the crate root is not known to declare.
    crate_names: Vec<String>,
    exported_macros: Vec<String>,
    /// For the crate root: what it declares.
    declared: HashSet<String>,
}

/// What the first pass gathers over the module files of one target.
struct Tree {
    kind: TargetKind,
    /// What the crate root declares.
    declared: HashSet<String>,
    seen: Mutex<HashSet<Visit>>,
    crate_names: Mutex<HashSet<String>>,
    exported: Mutex<HashSet<String>>,
    suspect: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn into_inner<T>(mutex: Mutex<T>) -> T {
    mutex.into_inner().unwrap_or_else(PoisonError::into_inner)
}

/// Where a file's `mod x;` declarations look for their files.
struct Places<'v> {
    /// For `#[path]` outside of inline modules: the file's own directory.
    beside: &'v Path,
    below: PathBuf,
    /// The directory of each inline module.
    inlines: Vec<PathBuf>,
}

impl<'v> Places<'v> {
    fn new(visit: &'v Visit, scan: &Scan) -> Places<'v> {
        let beside = visit.path.parent().unwrap_or(Path::new("/"));
        let mut places = Places {
            beside,
            below: if visit.owns_directory {
                beside.to_path_buf()
            } else {
                beside.join(visit.path.file_stem().unwrap_or_default())
            },
            inlines: Vec::with_capacity(scan.inlines.len()),
        };
        // The modules around an inline one come before it.
        for inline in &scan.inlines {
            let (dir, path_dir) = places.of(inline.inside);
            let own = match inline.path {
                Some(path) => normalize(&path_dir.join(path)),
                None => dir.join(inline.name),
            };
            places.inlines.push(own);
        }
        places
    }

    /// The directories for `mod x;` and for `#[path]` inside an inline module, or outside of any.
    fn of(&self, inline: Option<usize>) -> (&Path, &Path) {
        match inline {
            Some(index) => (&self.inlines[index], &self.inlines[index]),
            None => (&self.below, self.beside),
        }
    }

    /// The file of a `mod x;` in the file `visit`.
    fn file(&self, disk: &Disk, visit: &Visit, module: &Mod) -> Option<Visit> {
        let (dir, path_dir) = self.of(module.inside);
        let found = |path: PathBuf, owns_directory: bool| {
            disk.is_file(&path).then_some(Visit {
                path,
                owns_directory,
                test: visit.test || module.test,
                conditional: visit.conditional || module.conditional,
            })
        };
        match module.path {
            Some(path) => found(normalize(&path_dir.join(path)), true),
            None => found(dir.join(format!("{}.rs", module.name)), false)
                .or_else(|| found(dir.join(module.name).join("mod.rs"), true)),
        }
    }
}

/// The files that `mod` items lead to from a crate root, each with how many modules below the root it is,
/// and whether every one of them could be followed.
pub(crate) fn module_files(disk: &Disk, root: &Path) -> (Vec<(PathBuf, usize)>, bool) {
    let mut files = Vec::new();
    let mut sure = true;
    let mut seen = HashSet::new();
    let mut open = vec![(
        Visit {
            path: root.to_path_buf(),
            owns_directory: true,
            test: false,
            conditional: false,
        },
        0,
    )];
    while let Some((visit, depth)) = open.pop() {
        if depth > 64 || !seen.insert((visit.clone(), depth)) {
            sure &= depth <= 64;
            continue;
        }
        read_text(&visit.path, |text| {
            let scan = scan(text);
            sure &= !scan.unsure;
            let places = Places::new(&visit, &scan);
            for module in &scan.mods {
                let around = std::iter::successors(module.inside, |at| scan.inlines[*at].inside);
                let below = depth + around.count() + 1;
                open.extend(places.file(disk, &visit, module).map(|next| (next, below)));
            }
        });
        files.push((visit.path, depth));
    }
    (files, sure)
}

impl<'a> FirstPass<'a> {
    fn new(workspace: &'a Workspace<'a>, options: &'a Options, package: &'a Package) -> Self {
        FirstPass {
            workspace,
            options,
            package,
            lib_name: normalize_crate_lib_name(&package.lib_name),
            names: workspace.plain_names(package),
        }
    }

    /// Whether a target may have something to report. False only when it certainly has not: whatever is
    /// left out here would be a finding that is never made.
    fn suspects(&self, kind: TargetKind, root: &Path) -> bool {
        let start = Visit {
            path: root.to_path_buf(),
            owns_directory: true,
            test: false,
            conditional: false,
        };
        let open = self.look(kind, &start, None);
        if open.suspect {
            return true;
        }
        let tree = Tree {
            kind,
            declared: open.declared,
            seen: Mutex::new(HashSet::from([start.clone()])),
            crate_names: Mutex::new(open.crate_names.into_iter().collect()),
            exported: Mutex::new(open.exported_macros.into_iter().collect()),
            suspect: AtomicBool::new(false),
        };
        self.descend(&tree, open.mods);
        if tree.suspect.into_inner() {
            return true;
        }
        let exported = into_inner(tree.exported);
        let mut crate_names = into_inner(tree.crate_names);
        crate_names.retain(|name| !exported.contains(name));
        self.find(kind, &start, &start, &mut crate_names, &mut HashSet::new());
        !crate_names.is_empty()
    }

    /// Looks at module files and at what each of them leads to, without waiting for its siblings.
    fn descend(&self, tree: &Tree, mut files: Vec<Visit>) {
        if !files.is_empty() {
            let mut seen = lock(&tree.seen);
            files.retain(|visit| seen.insert(visit.clone()));
        }
        files.par_iter().with_max_len(1).for_each(|visit| {
            // One suspicion settles the whole target.
            if tree.suspect.load(Ordering::Relaxed) {
                return;
            }
            let open = self.look(tree.kind, visit, Some(&tree.declared));
            if open.suspect {
                tree.suspect.store(true, Ordering::Relaxed);
                return;
            }
            if !open.crate_names.is_empty() {
                lock(&tree.crate_names).extend(open.crate_names);
            }
            if !open.exported_macros.is_empty() {
                lock(&tree.exported).extend(open.exported_macros);
            }
            self.descend(tree, open.mods);
        });
    }

    /// Takes from `names` those that a module declares or imports with globs of the crate's own modules.
    /// For the crate root, `start`, only the globs matter here.
    fn find(
        &self,
        kind: TargetKind,
        start: &Visit,
        module: &Visit,
        names: &mut HashSet<String>,
        seen: &mut HashSet<PathBuf>,
    ) {
        if names.is_empty() || !seen.insert(module.path.clone()) {
            return;
        }
        read_text(&module.path, |text| {
            let scan = scan(text);
            if scan.unsure || scan.conditional {
                return;
            }
            if module != start {
                for declared in &scan.declared {
                    names.remove(declared.name);
                }
            }
            for glob in &scan.globs {
                let (from, rest) = match glob.as_slice() {
                    ["crate", rest @ ..] => (start, rest),
                    ["self", rest @ ..] => (module, rest),
                    path => (module, path),
                };
                if let Some(target) = self.follow(kind, from, rest) {
                    self.find(kind, start, &target, names, seen);
                }
            }
        });
    }

    /// The module file at `path` from another one, through `mod x;` declarations that every build has.
    fn follow(&self, kind: TargetKind, from: &Visit, path: &[&str]) -> Option<Visit> {
        let mut current = from.clone();
        for name in path {
            current = read_text(&current.path, |text| {
                let scan = scan(text);
                if scan.unsure || scan.conditional {
                    return None;
                }
                let places = Places::new(&current, &scan);
                let module = scan.mods.iter().find(|module| {
                    module.name == *name
                        && module.inside.is_none()
                        && !module.conditional
                        && self.compiled(kind, &current, module.test)
                })?;
                places.file(self.workspace.disk, &current, module)
            })??;
        }
        Some(current)
    }

    /// Whether code of a file is looked at: what only `--test` compiles is not, in a build without it.
    fn compiled(&self, kind: TargetKind, visit: &Visit, test: bool) -> bool {
        let cfg = if test || visit.test {
            Cfg::Test
        } else {
            Cfg::Live
        };
        compiles(kind, cfg, self.options.tests)
    }

    fn look(&self, kind: TargetKind, visit: &Visit, root: Option<&HashSet<String>>) -> Open {
        read_text(&visit.path, |text| {
            self.judge(kind, visit, root, &scan(text))
        })
        // syn cannot read it either, and says nothing about a file it cannot read.
        .unwrap_or_default()
    }

    fn judge(
        &self,
        kind: TargetKind,
        visit: &Visit,
        root: Option<&HashSet<String>>,
        scan: &Scan,
    ) -> Open {
        let suspect = Open {
            suspect: true,
            ..Open::default()
        };
        if scan.unsure {
            return suspect;
        }
        let compiled = |test: bool| self.compiled(kind, visit, test);
        let undeclared = scan.roots.iter().any(|name| {
            compiled(name.test)
                && !self.package.edition_2015
                && !self.allows(kind, visit.test || name.test, name.name)
                && !NEVER_CRATES.contains(&name.name)
                && self.workspace.crate_named(name.name).is_some()
                && !(name.top
                    && !name.external
                    && scan
                        .declared
                        .iter()
                        .any(|d| d.name == name.name && !d.from_itself))
        });
        if undeclared {
            return suspect;
        }

        let mut open = Open::default();
        let own;
        let declared = match root {
            Some(declared) => declared,
            None => {
                own = scan
                    .declared
                    .iter()
                    .filter(|d| !d.from_root)
                    .map(|d| d.name.to_string())
                    .collect();
                &own
            }
        };
        open.crate_names = scan
            .crate_names
            .iter()
            .filter(|(name, test)| {
                compiled(*test)
                    && !matches!(*name, "self" | "super" | "crate" | "_")
                    && !declared.contains(*name)
            })
            .map(|(name, _)| name.to_string())
            .collect();
        if !visit.conditional && !scan.conditional {
            open.exported_macros = scan.exported_macros.iter().map(|m| m.to_string()).collect();
        }
        if root.is_none() {
            open.declared = declared.clone();
        }

        let places = Places::new(visit, scan);
        for module in scan.mods.iter().filter(|module| compiled(module.test)) {
            match places.file(self.workspace.disk, visit, module) {
                Some(file) => open.mods.push(file),
                None => return suspect,
            }
        }
        open
    }

    /// `DependencyNames::allowed`, without looking for library names outside the workspace.
    fn allows(&self, target: TargetKind, test: bool, name: &str) -> bool {
        let kinds = self.names.get(name).copied().unwrap_or_default();
        if target == TargetKind::Build {
            return kinds.has(DepKind::Build);
        }
        let dev = test
            || matches!(
                target,
                TargetKind::Test | TargetKind::Bench | TargetKind::Example
            );
        kinds.has(DepKind::Normal)
            || (dev && kinds.has(DepKind::Dev))
            || (target != TargetKind::Lib && self.lib_name == name)
    }
}

/// What the check of every workspace adds to.
#[derive(Default)]
struct Found {
    raw: Mutex<Vec<Raw>>,
    crates: Mutex<HashSet<PathBuf>>,
    /// The workspaces that were started, with the paths they were checked for.
    seen: Mutex<HashSet<(PathBuf, Vec<PathBuf>)>>,
}

/// Checks the Cargo workspace at `root`, and beside it every standalone workspace that it excludes.
fn check_workspace<'s>(
    scope: &rayon::Scope<'s>,
    disk: &'s Disk,
    root: PathBuf,
    scopes: Vec<PathBuf>,
    options: &'s Options,
    found: &'s Found,
) {
    if !lock(&found.seen).insert((root.clone(), scopes.clone())) {
        return;
    }
    let root = root.as_path();
    let workspace = Workspace::load(root, disk);
    for dir in &workspace.standalone {
        if scopes
            .iter()
            .any(|scope| inside(scope, dir) || inside(dir, scope))
        {
            let (dir, scopes) = (dir.clone(), scopes.clone());
            scope.spawn(move |scope| check_workspace(scope, disk, dir, scopes, options, found));
        }
    }
    let in_scope = |path: &Path| scopes.iter().any(|scope| inside(scope, path));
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
    // Libraries outside the requested paths may still be read: glob imports resolve into them.
    let compilations: Vec<Compilation> = workspace
        .packages
        .iter()
        .enumerate()
        .flat_map(|(index, package)| {
            package.targets.iter().map(move |target| Compilation {
                package: index,
                kind: target.kind,
                root: &target.root,
                unit: OnceLock::new(),
            })
        })
        .collect();
    let first: Vec<Option<FirstPass>> = workspace
        .packages
        .par_iter()
        .zip(&wanted)
        .map(|(package, wanted)| wanted.then(|| FirstPass::new(&workspace, options, package)))
        .collect();
    let resolver = Resolver {
        workspace: &workspace,
        compilations: &compilations,
        options,
        libraries: compilations
            .iter()
            .enumerate()
            .filter(|(_, compilation)| compilation.kind == TargetKind::Lib)
            .map(|(index, compilation)| {
                (workspace.packages[compilation.package].dir.as_path(), index)
            })
            .collect(),
    };
    // Each target goes all the way on its own, so that no core waits for the slowest one.
    let mut out: Vec<Raw> = (0..compilations.len())
        .into_par_iter()
        .with_max_len(1)
        .flat_map_iter(|index| {
            let compilation = &compilations[index];
            let tested = matches!(
                compilation.kind,
                TargetKind::Test | TargetKind::Bench | TargetKind::Example
            );
            let suspect = (options.tests || !tested)
                && first[compilation.package].as_ref().is_some_and(|first| {
                    options.parse_all || first.suspects(compilation.kind, compilation.root)
                });
            if suspect {
                resolver.check(index)
            } else {
                Vec::new()
            }
        })
        .collect();
    let checked = workspace
        .packages
        .iter()
        .zip(&wanted)
        .filter(|(_, wanted)| **wanted);
    lock(&found.crates).extend(checked.map(|(package, _)| package.dir.clone()));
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
    lock(&found.raw).append(&mut out);
}

pub struct Report {
    pub findings: Vec<Finding>,
    pub crates: usize,
}

/// Runs the Rust resolution rules over the Cargo workspaces that contain `roots`, reporting on the
/// crates inside them. A `root` that is a file other than a `.rs` file or a Cargo.toml selects nothing.
pub fn check(disk: &Disk, roots: &[PathBuf], options: &Options) -> Report {
    let mut workspaces: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for root in roots {
        let start = if disk.is_dir(root) {
            root.as_path()
        } else if root.extension().is_some_and(|e| e == "rs") || file_name(root) == "Cargo.toml" {
            match root.parent() {
                Some(parent) => parent,
                None => continue,
            }
        } else {
            continue;
        };
        let Some(workspace) = workspace_root(disk, start) else {
            continue;
        };
        workspaces.entry(workspace).or_default().push(root.clone());
    }

    let found = Found::default();
    rayon::scope(|scope| {
        for (root, scopes) in workspaces {
            let found = &found;
            scope.spawn(move |scope| check_workspace(scope, disk, root, scopes, options, found));
        }
    });

    // One finding per file, rule and message, at its first occurrence: a file shared by several
    // targets, or a crate name used fifty times, is still one thing to fix.
    let mut first: BTreeMap<(PathBuf, &'static str, String), Raw> = BTreeMap::new();
    for item in into_inner(found.raw) {
        let key = (item.file.clone(), item.rule, item.message.clone());
        match first.get(&key) {
            Some(existing) if existing.span.start <= item.span.start => {}
            _ => {
                first.insert(key, item);
            }
        }
    }
    // Sorted by file, so each file's findings are together.
    let first: Vec<Raw> = first.into_values().collect();
    let findings = first
        .par_chunk_by(|a, b| a.file == b.file)
        .flat_map_iter(|items| {
            let file = &items[0].file;
            let text = std::fs::read_to_string(file).unwrap_or_default();
            let index = LineIndex::new(&text);
            let finding = |item: &Raw| {
                let (line, column) = index.position(&text, item.span.start);
                let (end_line, end_column) = index.position(&text, item.span.end);
                Finding {
                    file: display(file),
                    rule_id: format!("flatcap/{}", item.rule),
                    message_id: item.message_id.to_string(),
                    message: item.message.clone(),
                    line,
                    column,
                    end_line,
                    end_column,
                    start: item.span.start as u32,
                    end: item.span.end as u32,
                    fix: None,
                }
            };
            items.iter().map(finding).collect::<Vec<_>>()
        })
        .collect();
    let crates = into_inner(found.crates).len();
    Report { findings, crates }
}
