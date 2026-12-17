//! The `flatcap/*` rules over JavaScript and TypeScript files and package manifests.

use crate::facts::{Facts, Spec, StmtKind};
use crate::json::{map_entry, Entry};
use crate::layout;
use crate::manifest::{manifest_problems, reverse_dns_name, DEPENDENCY_FIELDS};
use crate::paths::*;
use crate::rust::{collect_scan, has_package_cargo, rust_package_problems, Scan};
use crate::workspace::{
    clean_specifier, export_entry, file_exists, local_target, package_name, relative_specifier,
    Env, PackageInfo,
};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub rule: &'static str,
    pub message_id: &'static str,
    pub message: String,
    pub start: u32,
    pub end: u32,
    /// The workspace-relative file a workspace finding is about (a package.json, Cargo.toml or stray
    /// file), when that is not the checked file. The finding is reported once, at that file.
    pub subject: Option<String>,
}

struct Reporter {
    out: Vec<Diagnostic>,
}

impl Reporter {
    fn report(
        &mut self,
        rule: &'static str,
        message_id: &'static str,
        message: String,
        start: u32,
        end: u32,
    ) {
        self.out.push(Diagnostic {
            rule,
            message_id,
            message,
            start,
            end,
            subject: None,
        });
    }

    /// A finding about another file of the workspace, reported once at that file.
    fn report_about(
        &mut self,
        rule: &'static str,
        message_id: &'static str,
        message: String,
        subject: String,
    ) {
        self.out.push(Diagnostic {
            rule,
            message_id,
            message,
            start: 0,
            end: 0,
            subject: Some(subject),
        });
    }
}

const NODE_BUILTINS: &[&str] = include!("builtins.in");
const SCHEME_ONLY_BUILTINS: [&str; 5] = ["test", "sqlite", "sea", "test/reporters", "ffi"];

/// `module.isBuiltin(specifier)`.
fn is_builtin(specifier: &str) -> bool {
    match specifier.strip_prefix("node:") {
        Some(rest) => NODE_BUILTINS.contains(&rest) || SCHEME_ONLY_BUILTINS.contains(&rest),
        None => NODE_BUILTINS.contains(&specifier),
    }
}

fn scan_for<'a>(env: &Env<'a>) -> Arc<OnceLock<Scan>> {
    env.ctx.scans.entry(env.root.clone()).or_default().clone()
}

/// Everything `package-manifest` says about one package, computed once per run.
fn package_problem_list(env: &Env, info: &PackageInfo, scan: Option<&Scan>) -> Vec<String> {
    let cell = env
        .ctx
        .package_problems
        .entry(info.dir.clone())
        .or_default()
        .clone();
    cell.get_or_init(|| {
        let mut problems = manifest_problems(env, info);
        if let Some(scan) = scan {
            problems.extend(rust_package_problems(
                env,
                info,
                &scan.crate_catalog,
                &scan.root_catalog,
            ));
        }
        problems
    })
    .clone()
}

fn package_manifest(env: &Env, r: &mut Reporter) {
    let full_walk = env.filename.parent() == Some(env.root.as_path());
    // Everything else reports only on the owning package, so an unmanaged file needs no workspace.
    if !full_walk && !env.active() {
        return;
    }
    let owner = env.owner.clone();
    let needs_scan = full_walk || owner.as_ref().is_some_and(|o| has_package_cargo(&o.dir));
    let cell = scan_for(env);
    let scan: Option<&Scan> = if needs_scan {
        Some(cell.get_or_init(|| collect_scan(env)))
    } else {
        None
    };
    let packages: Vec<Arc<PackageInfo>> = if full_walk {
        scan.map(|s| s.packages.clone()).unwrap_or_default()
    } else {
        owner.into_iter().collect()
    };
    let mut names: Vec<(Option<String>, usize)> = Vec::new();
    for info in &packages {
        match names.iter_mut().find(|(n, _)| *n == info.name) {
            Some(entry) => entry.1 += 1,
            None => names.push((info.name.clone(), 1)),
        }
    }
    if full_walk {
        if let Some(scan) = scan {
            let shared: Vec<&String> = scan
                .workspace_problems
                .iter()
                .chain(scan.stray_problems.iter())
                .collect();
            if !shared.is_empty() {
                let detail = shared
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join("; ");
                r.report_about(
                    "package-manifest",
                    "invalidManifest",
                    format!("Cargo.toml: {detail}."),
                    "Cargo.toml".to_string(),
                );
            }
        }
    }
    for info in &packages {
        let mut problems = package_problem_list(env, info, scan);
        if let Some(name) = &info.name {
            if names
                .iter()
                .find(|(n, _)| n.as_deref() == Some(name.as_str()))
                .is_some_and(|(_, c)| *c > 1)
            {
                problems.push(format!("duplicate workspace name {name}"));
            }
        }
        if !problems.is_empty() {
            let manifest = relative_path(&env.root, &info.dir.join("package.json"));
            r.report_about(
                "package-manifest",
                "invalidManifest",
                format!("{manifest}: {}.", problems.join("; ")),
                manifest,
            );
        }
    }
}

use crate::workspace::relative_path;

struct Restriction {
    message_id: &'static str,
    parent: String,
}

fn restriction(env: &Env, imported: &str) -> Option<Restriction> {
    let owner = env.owner.as_ref()?;
    let current = owner.name.as_deref();
    if current == Some(imported) {
        return None;
    }
    let slash = imported.find('/').map(|i| i + 1).unwrap_or(0);
    let parts: Vec<&str> = imported[slash..].split('.').collect();
    let scope = &imported[..slash];
    for index in 0..parts.len() {
        if !parts[index].starts_with('_') {
            continue;
        }
        let parent = format!("{scope}{}", parts[..index].join("."));
        let restricted_tree = format!("{scope}{}", parts[..=index].join("."));
        let private = parts[index].starts_with("__");
        // A private implementation can own further internal packages, but sibling consumers cannot
        // use a deeper protected segment to bypass the outer private boundary.
        let owns_inside = current.is_some_and(|c| {
            c.starts_with(&format!("{restricted_tree}.")) && imported.starts_with(&format!("{c}."))
        });
        let allowed = if private {
            current == Some(parent.as_str())
                || current == Some(restricted_tree.as_str())
                || owns_inside
        } else {
            current == Some(parent.as_str())
                || current.is_some_and(|c| c.starts_with(&format!("{parent}.")))
        };
        if env.detached || !allowed {
            return Some(Restriction {
                message_id: if private {
                    "privateImport"
                } else {
                    "internalImport"
                },
                parent,
            });
        }
    }
    None
}

fn crosses_package(env: &Env, file: &Path) -> bool {
    let Some(owner) = &env.owner else { return true };
    if !inside(&owner.dir, file) {
        return true;
    }
    let mut candidates: Vec<PathBuf> = vec![file.to_path_buf()];
    for ext in [".ts", ".tsx", ".js", ".jsx", ".mts", ".cts", ".mjs", ".cjs"] {
        let mut name = file.as_os_str().to_os_string();
        name.push(ext);
        candidates.push(PathBuf::from(name));
    }
    for candidate in candidates {
        if let (Ok(real_dir), Ok(real_file)) = (
            std::fs::canonicalize(&owner.dir),
            std::fs::canonicalize(&candidate),
        ) {
            if !inside(&real_dir, &real_file) {
                return true;
            }
            break;
        }
    }
    let mut dir = file.parent().map(Path::to_path_buf).unwrap_or_default();
    while dir != owner.dir && inside(&owner.dir, &dir) {
        if exists(&dir.join("package.json")) {
            return true;
        }
        match dir.parent() {
            Some(parent) if parent != dir => dir = parent.to_path_buf(),
            _ => break,
        }
    }
    false
}

/// Calls `callback` for a specifier and for every alias target it reaches through `#imports`.
fn for_specifiers(env: &Env, facts: &Facts, mut callback: impl FnMut(&Spec, &str, Option<&Entry>)) {
    let Some(owner) = &env.owner else { return };
    if env.ignored {
        return;
    }
    fn visit(
        owner: &PackageInfo,
        node: &Spec,
        value: &str,
        seen: &mut Vec<String>,
        callback: &mut impl FnMut(&Spec, &str, Option<&Entry>),
    ) {
        let value = clean_specifier(value);
        if value.starts_with('#') {
            if seen.iter().any(|s| s == value) {
                callback(
                    node,
                    value,
                    Some(&Entry {
                        found: true,
                        targets: Vec::new(),
                        circular: true,
                    }),
                );
                return;
            }
            seen.push(value.to_string());
            let imports = owner.manifest.as_ref().and_then(|m| m.get("imports"));
            let entry = map_entry(imports, value);
            callback(node, value, Some(&entry));
            for target in &entry.targets {
                if !target.starts_with("./") {
                    let mut seen = seen.clone();
                    visit(owner, node, target, &mut seen, callback);
                }
            }
        } else {
            callback(node, value, None);
        }
    }
    for node in &facts.specifiers {
        visit(owner, node, &node.value, &mut Vec::new(), &mut callback);
    }
}

fn dependency_declared(owner: &PackageInfo, name: &str) -> bool {
    DEPENDENCY_FIELDS
        .iter()
        .any(|field| match owner.field(field) {
            Some(Value::Object(map)) => map.contains_key(name),
            _ => false,
        })
}

fn specifier_rules(env: &Env, facts: &Facts, r: &mut Reporter) {
    let scope_prefix = format!("{}/", env.scope);
    let Some(owner) = env.owner.clone() else {
        return;
    };
    let active = env.active();
    for_specifiers(env, facts, |node, specifier, entry| {
        let (start, end) = (node.start, node.end);
        // no-relative-imports
        if active && !env.test && !env.src && relative_specifier(specifier) {
            r.report(
                "no-relative-imports",
                "relativeImport",
                format!("Use a package import or #import instead of {specifier}."),
                start,
                end,
            );
        }
        // no-encapsulation-violating-imports
        if specifier.starts_with(&scope_prefix) {
            if let Some(v) = restriction(env, &package_name(specifier)) {
                let message = if v.message_id == "privateImport" {
                    format!(
                        "{specifier} is private to {}; detached packages cannot import it.",
                        v.parent
                    )
                } else {
                    format!(
                        "{specifier} is protected to {} and its descendants; detached packages cannot import it.",
                        v.parent
                    )
                };
                r.report(
                    "no-encapsulation-violating-imports",
                    v.message_id,
                    message,
                    start,
                    end,
                );
            }
        }
        // no-workspace-import-bypass
        if active || inside(&env.root, &env.filename) {
            let bypass = format!(
                "{specifier} bypasses a package boundary; import the package's public exports."
            );
            if specifier.starts_with('/') || specifier.starts_with("file:") {
                r.report(
                    "no-workspace-import-bypass",
                    "bypass",
                    bypass.clone(),
                    start,
                    end,
                );
            } else {
                if relative_specifier(specifier) {
                    let target =
                        resolve(env.filename.parent().unwrap_or(Path::new("/")), specifier);
                    if crosses_package(env, &target)
                        && (env.managed || inside(&env.packages, &target))
                    {
                        r.report(
                            "no-workspace-import-bypass",
                            "bypass",
                            bypass.clone(),
                            start,
                            end,
                        );
                    }
                }
                if let Some(entry) = entry {
                    for target in entry.targets.iter().filter(|s| s.starts_with("./")) {
                        let file = local_target(&owner.dir, target);
                        if file.as_ref().is_none_or(|f| crosses_package(env, f)) {
                            r.report(
                                "no-workspace-import-bypass",
                                "bypass",
                                bypass.clone(),
                                start,
                                end,
                            );
                            break;
                        }
                    }
                }
            }
        }
        // no-undeclared-dependencies
        if !((!active && !specifier.starts_with(&scope_prefix))
            || relative_specifier(specifier)
            || specifier.starts_with('#')
            || specifier.starts_with('/')
            || is_builtin(specifier)
            || specifier == "bun:test")
        {
            let name = package_name(specifier);
            if owner.name.as_deref() != Some(name.as_str()) && !dependency_declared(&owner, &name) {
                r.report(
                    "no-undeclared-dependencies",
                    "undeclaredDependency",
                    format!("Declare {name} in this package's dependencies (workspace: for local packages)."),
                    start,
                    end,
                );
            }
        }
        // no-unresolved-imports
        if let Some(entry) = entry {
            if active {
                let resolved = entry.targets.iter().any(|target| {
                    !target.starts_with("./")
                        || local_target(&owner.dir, target).is_some_and(|f| file_exists(&f))
                });
                if !entry.found || entry.targets.is_empty() || !resolved {
                    r.report(
                        "no-unresolved-imports",
                        "unresolvedImport",
                        format!(
                            "{specifier} has no existing target in this package's imports map."
                        ),
                        start,
                        end,
                    );
                }
            }
        }
        if specifier.starts_with(&scope_prefix) {
            let name = package_name(specifier);
            match env.resolve_package(&name) {
                None => r.report(
                    "no-unresolved-imports",
                    "unknownPackage",
                    format!("{specifier} does not resolve to a Flatcap workspace package."),
                    start,
                    end,
                ),
                Some(target) => {
                    let subpath = if specifier == name {
                        ".".to_string()
                    } else {
                        format!(".{}", &specifier[name.len()..])
                    };
                    let exported = export_entry(target.manifest.as_ref(), &subpath);
                    if !exported.found || exported.targets.is_empty() {
                        r.report(
                            "no-unresolved-imports",
                            "unexportedSubpath",
                            format!("{specifier} is not exposed by the target package's exports."),
                            start,
                            end,
                        );
                    } else if !exported.targets.iter().any(|value| {
                        local_target(&target.dir, value).is_some_and(|f| file_exists(&f))
                    }) {
                        r.report(
                            "no-unresolved-imports",
                            "missingExportTarget",
                            format!("{specifier} is exported but its target file does not exist."),
                            start,
                            end,
                        );
                    }
                }
            }
        }
    });
}

fn file_base_name(env: &Env) -> String {
    file_name(&env.filename)
}

fn private_script_rules(env: &Env, facts: &Facts, r: &mut Reporter) {
    if !env.active() || env.src || env.test || !file_base_name(env).starts_with('_') {
        return;
    }
    // no-export-from-private-file
    for export in &facts.exports {
        if !export.module_marker {
            r.report(
                "no-export-from-private-file",
                "exportFromPrivateFile",
                "Underscore script files cannot export; move reusable code into another module."
                    .to_string(),
                export.start,
                export.end,
            );
        }
    }
    // private-script-files
    if !env.text.starts_with("#!") {
        r.report(
            "private-script-files",
            "missingShebang",
            "Underscore script files must start with a shebang.".to_string(),
            facts.program_start,
            facts.program_end,
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let executable = std::fs::metadata(&env.filename)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false);
        if !executable {
            r.report(
                "private-script-files",
                "notExecutable",
                "Underscore script files must be executable (chmod +x).".to_string(),
                facts.program_start,
                facts.program_end,
            );
        }
    }
}

/// `foreignSource`: the other package `specifier` names, following `#` aliases, or `None` when it
/// names a file of this package (or this package itself).
fn foreign_source(env: &Env, specifier: &str, seen: &mut Vec<String>) -> Option<String> {
    let owner = env.owner.as_ref()?;
    let specifier = clean_specifier(specifier);
    if specifier.starts_with('#') {
        if seen.iter().any(|s| s == specifier) {
            return None;
        }
        seen.push(specifier.to_string());
        let imports = owner.manifest.as_ref().and_then(|m| m.get("imports"));
        for target in map_entry(imports, specifier).targets {
            if target.starts_with("./") {
                continue;
            }
            if let Some(found) = foreign_source(env, &target, seen) {
                return Some(found);
            }
        }
        return None;
    }
    if relative_specifier(specifier)
        || Path::new(specifier).is_absolute()
        || specifier.starts_with("file:")
    {
        return None;
    }
    let name = package_name(specifier);
    let own = owner.name.as_deref().unwrap_or("");
    // A package's own protected or private descendants are its implementation: only it can import them.
    let restricted_child = !own.is_empty()
        && name
            .strip_prefix(own)
            .and_then(|rest| rest.strip_prefix('.'))
            .is_some_and(|rest| rest.split('.').any(|part| part.starts_with('_')));
    (Some(name.as_str()) != owner.name.as_deref() && !restricted_child)
        .then(|| specifier.to_string())
}

fn no_cross_package_reexports(env: &Env, facts: &Facts, r: &mut Reporter) {
    if !env.active() || env.wrapper {
        return;
    }
    for statement in &facts.statements {
        let Some(source) = &statement.source else {
            continue;
        };
        if statement.exports_nothing {
            continue;
        }
        if let Some(specifier) = foreign_source(env, &source.value, &mut Vec::new()) {
            r.report(
                "no-cross-package-reexports",
                "reexportFrom",
                format!("Do not re-export {specifier}: import from it where its names are used. Only npm wrappers re-export another package."),
                statement.start,
                statement.end,
            );
        }
    }
    for export in &facts.named_exports {
        // The last import of a name wins, as in a Map keyed by local names.
        let Some((_, source)) = facts
            .imported
            .iter()
            .rev()
            .find(|(name, _)| *name == export.name)
        else {
            continue;
        };
        if let Some(specifier) = foreign_source(env, source, &mut Vec::new()) {
            r.report(
                "no-cross-package-reexports",
                "reexportBinding",
                format!(
                    "Do not re-export {} from {specifier}: import it from there where it is used. Only npm wrappers re-export another package.",
                    export.name
                ),
                export.start,
                export.end,
            );
        }
    }
}

fn public_entrypoints(env: &Env, facts: &Facts, r: &mut Reporter) {
    if !env.active() {
        return;
    }
    let entry = file_base_name(env).starts_with('+')
        || env.folders.first().map(String::as_str) == Some("+");
    for statement in &facts.statements {
        if statement.kind == StmtKind::ExportAll && !env.wrapper {
            r.report(
                "public-entrypoints",
                "wildcardExport",
                "List named public exports explicitly; export * is reserved for npm wrappers."
                    .to_string(),
                statement.start,
                statement.end,
            );
        }
        // `export {}` is the TypeScript module marker: a package with nothing to export may have only that.
        if !entry || statement.module_marker {
            continue;
        }
        let reexport = matches!(statement.kind, StmtKind::ExportNamed | StmtKind::ExportAll)
            && statement.source.is_some()
            && !statement.has_declaration;
        if !reexport {
            r.report(
                "public-entrypoints",
                "implementationInEntrypoint",
                "Public + entrypoints must contain only re-exports; move implementation into another module.".to_string(),
                statement.start,
                statement.end,
            );
            continue;
        }
        let source = statement.source.as_ref().unwrap();
        let specifier = source.value.as_str();
        if !specifier.starts_with('#') && (!env.wrapper || relative_specifier(specifier)) {
            r.report(
                "public-entrypoints",
                "nonSubpathExport",
                "Re-export local implementation through #imports; only npm wrappers may re-export upstream packages."
                    .to_string(),
                source.start,
                source.end,
            );
        }
    }
}

fn generated_files(env: &Env, facts: &Facts, r: &mut Reporter) {
    if !env.active() {
        return;
    }
    let name = file_base_name(env);
    let notice = crate::generated::has_generated_notice(env.text);
    // From the file's start, which the notice is about.
    let (start, end) = (0, facts.program_end);
    if name.starts_with('-') && !notice {
        r.report(
            "generated-files",
            "missingNotice",
            format!("Dash-prefixed files are generated: {name} must open with a comment that says so, such as `// Generated by <tool>. Do not edit.`"),
            start,
            end,
        );
    } else if !name.starts_with('-') && notice {
        r.report(
            "generated-files",
            "unprefixedGenerated",
            format!("Generated files are named with a leading dash: rename {name} to -{name}, and have its generator write that name."),
            start,
            end,
        );
    }
}

fn simple_rules(env: &Env, facts: &Facts, r: &mut Reporter) {
    let (start, end) = (facts.program_start, facts.program_end);
    // flat-package-files
    if inside(&env.packages, &env.filename) && !env.ignored {
        if !env.managed {
            r.report(
                "flat-package-files",
                "missingPackage",
                "Source under packages/ must belong to a Flatcap package with its own package.json.".to_string(),
                start,
                end,
            );
        } else if !(env.src || env.test || env.folders.first().map(String::as_str) == Some("+"))
            && dirname_str(&env.relative) != "."
        {
            r.report(
                "flat-package-files",
                "nestedPackageFile",
                format!(
                    "Flatcap code must live beside package.json; move {} into its own package.",
                    env.relative
                ),
                start,
                end,
            );
        }
    }
    if env.active() {
        let owner = env.owner.as_ref().unwrap();
        let name = owner.name.clone().unwrap_or_else(|| "null".to_string());
        // package-name
        if !reverse_dns_name().is_match(owner.name.as_deref().unwrap_or("")) {
            r.report(
                "package-name",
                "invalidPackageName",
                format!("{name} is not a scoped Flatcap reverse-DNS package name."),
                start,
                end,
            );
        }
        // package-name-matches-path
        let expected = env.expected_name(&owner.dir);
        if owner.name.as_deref() != Some(expected.as_str()) {
            r.report(
                "package-name-matches-path",
                "packageNameDoesNotMatchPath",
                format!("{name} must be named {expected} to match its directory."),
                start,
                end,
            );
        }
    }
}

fn layout_rules(env: &Env, facts: &Facts, r: &mut Reporter) {
    let (start, end) = (facts.program_start, facts.program_end);
    let at_root = env.filename.parent() == Some(env.root.as_path());
    // no-unpackaged-files: a repository-level check, run when a root-level file is linted.
    if at_root {
        for file in layout::unpackaged_files(env) {
            r.report_about(
                "no-unpackaged-files",
                "unpackagedFile",
                format!("{file} does not belong to a package: an ancestor directory up to packagesDir needs a package.json."),
                file,
            );
        }
    }
    // component-packages
    if inside(&env.root, &env.filename) {
        let file = relative_path(&env.root, &env.filename);
        if layout::component_problem(env, &file) == Some(layout::ComponentProblem::Source) {
            r.report(
                "component-packages",
                "componentSource",
                format!("{file}: move the component source into a workspace subpackage."),
                start,
                end,
            );
        }
    }
    if at_root {
        for file in layout::repository_files(env, &layout::component_roots(env)) {
            if file.rsplit('/').next() == Some("package.json")
                && layout::component_problem(env, &file) == Some(layout::ComponentProblem::Group)
            {
                r.report_about(
                    "component-packages",
                    "componentGroupPackage",
                    format!("{file}: a components/ or _components/ folder groups packages and cannot be a package itself; declare component packages in subdirectories."),
                    file,
                );
            }
        }
    }
}

pub fn check_file(env: &Env, facts: &Facts) -> Vec<Diagnostic> {
    let mut reporter = Reporter { out: Vec::new() };
    simple_rules(env, facts, &mut reporter);
    layout_rules(env, facts, &mut reporter);
    package_manifest(env, &mut reporter);
    specifier_rules(env, facts, &mut reporter);
    private_script_rules(env, facts, &mut reporter);
    no_cross_package_reexports(env, facts, &mut reporter);
    public_entrypoints(env, facts, &mut reporter);
    generated_files(env, facts, &mut reporter);
    reporter.out
}
