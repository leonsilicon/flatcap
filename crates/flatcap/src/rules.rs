//! The `flatcap/*` rules over JavaScript and TypeScript files.

use crate::disk::PackageInfo;
use crate::facts::{Facts, Spec, StmtKind};
use crate::json::{export_entry, map_entry, Entry};
use crate::manifest::{is_reverse_dns_name, DEPENDENCY_FIELDS};
use crate::paths::*;
use crate::workspace::{clean_specifier, local_target, package_name, relative_specifier, Dir};
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Diagnostic {
    pub rule: &'static str,
    pub message_id: &'static str,
    pub message: String,
    pub start: u32,
    pub end: u32,
}

/// One file to check.
pub struct Source<'a> {
    pub dir: &'a Dir<'a>,
    pub name: &'a str,
    pub path: &'a Path,
    pub text: &'a str,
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
        });
    }
}

const NODE_BUILTINS: &[&str] = include!("builtins.in");
const SCHEME_ONLY_BUILTINS: [&str; 5] = ["test", "sqlite", "sea", "test/reporters", "ffi"];

/// `module.isBuiltin(specifier)`.
fn is_builtin(specifier: &str) -> bool {
    match specifier.strip_prefix("node:") {
        Some(rest) => {
            NODE_BUILTINS.binary_search(&rest).is_ok() || SCHEME_ONLY_BUILTINS.contains(&rest)
        }
        None => NODE_BUILTINS.binary_search(&specifier).is_ok(),
    }
}

struct Restriction {
    message_id: &'static str,
    parent: String,
}

fn restriction(dir: &Dir, imported: &str) -> Option<Restriction> {
    let owner = dir.owner.as_ref()?;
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
        if dir.detached || !allowed {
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

/// Whether `file` is outside the package that owns `dir`: elsewhere, behind a symlink or in a package
/// further down.
fn crosses_package(dir: &Dir, file: &Path) -> bool {
    let Some(owner) = &dir.owner else { return true };
    let disk = dir.root.disk;
    if !inside(&owner.dir, file) {
        return true;
    }
    // The specifier may leave out the extension.
    let escapes = disk.escapes(&owner.dir, file).or_else(|| {
        [".ts", ".tsx", ".js", ".jsx", ".mts", ".cts", ".mjs", ".cjs"]
            .iter()
            .find_map(|extension| {
                let mut name = file.as_os_str().to_os_string();
                name.push(extension);
                disk.escapes(&owner.dir, &PathBuf::from(name))
            })
    });
    escapes == Some(true)
        || file
            .ancestors()
            .skip(1)
            .take_while(|dir| *dir != owner.dir && inside(&owner.dir, dir))
            .any(|dir| disk.has(dir, "package.json"))
}

/// Calls `callback` for a specifier and for every alias target it reaches through `#imports`.
fn for_specifiers(
    owner: &PackageInfo,
    facts: &Facts,
    mut callback: impl FnMut(&Spec, &str, Option<&Entry>),
) {
    fn visit(
        owner: &PackageInfo,
        node: &Spec,
        value: &str,
        seen: &mut Vec<String>,
        callback: &mut impl FnMut(&Spec, &str, Option<&Entry>),
    ) {
        let value = clean_specifier(value);
        if !value.starts_with('#') {
            callback(node, value, None);
            return;
        }
        if seen.iter().any(|s| s == value) {
            let circular = Entry {
                found: true,
                circular: true,
                ..Entry::default()
            };
            callback(node, value, Some(&circular));
            return;
        }
        let entry = map_entry(owner.field("imports"), value);
        callback(node, value, Some(&entry));
        // `seen` holds the aliases on the way here, not those of the targets beside this one.
        seen.push(value.to_string());
        for target in &entry.targets {
            if !target.starts_with("./") {
                visit(owner, node, target, seen, callback);
            }
        }
        seen.pop();
    }
    for node in &facts.specifiers {
        visit(owner, node, node.value, &mut Vec::new(), &mut callback);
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

fn specifier_rules(file: &Source, facts: &Facts, r: &mut Reporter) {
    let dir = file.dir;
    let (root, disk) = (dir.root, dir.root.disk);
    let Some(owner) = dir.owner.as_deref().filter(|_| !dir.ignored) else {
        return;
    };
    let active = dir.active();
    for_specifiers(owner, facts, |node, specifier, entry| {
        let (start, end) = (node.start, node.end);
        let scoped = specifier.starts_with(&root.scope_prefix);
        // no-relative-imports
        if active && !dir.test && !dir.src && relative_specifier(specifier) {
            r.report(
                "no-relative-imports",
                "relativeImport",
                format!("Use a package import or #import instead of {specifier}."),
                start,
                end,
            );
        }
        // no-encapsulation-violating-imports
        if scoped {
            if let Some(v) = restriction(dir, package_name(specifier)) {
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
        if active || dir.in_root {
            let bypasses = if specifier.starts_with('/') || specifier.starts_with("file:") {
                true
            } else if relative_specifier(specifier) {
                let target = resolve(&dir.path, specifier);
                (dir.managed || inside(&root.packages, &target)) && crosses_package(dir, &target)
            } else {
                entry.is_some_and(|entry| {
                    entry
                        .targets
                        .iter()
                        .filter(|target| target.starts_with("./"))
                        .any(|target| {
                            local_target(disk, &owner.dir, target)
                                .is_none_or(|file| crosses_package(dir, &file))
                        })
                })
            };
            if bypasses {
                r.report(
                    "no-workspace-import-bypass",
                    "bypass",
                    format!(
                        "{specifier} bypasses a package boundary; import the package's public exports."
                    ),
                    start,
                    end,
                );
            }
        }
        // no-undeclared-dependencies
        if !((!active && !scoped)
            || relative_specifier(specifier)
            || specifier.starts_with('#')
            || specifier.starts_with('/')
            || is_builtin(specifier)
            || specifier == "bun:test")
        {
            let name = package_name(specifier);
            if owner.name.as_deref() != Some(name) && !dependency_declared(owner, name) {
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
                        || local_target(disk, &owner.dir, target).is_some_and(|f| disk.is_file(&f))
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
        if scoped {
            let name = package_name(specifier);
            match root.resolve_package(name) {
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
                        local_target(disk, &target.dir, value).is_some_and(|f| disk.is_file(&f))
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

fn private_script_rules(file: &Source, facts: &Facts, r: &mut Reporter) {
    let dir = file.dir;
    if !dir.active() || dir.src || dir.test || !file.name.starts_with('_') {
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
    if !file.text.starts_with("#!") {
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
        let executable = std::fs::metadata(file.path)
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
fn foreign_source(owner: &PackageInfo, specifier: &str, seen: &mut Vec<String>) -> Option<String> {
    let specifier = clean_specifier(specifier);
    if specifier.starts_with('#') {
        if seen.iter().any(|s| s == specifier) {
            return None;
        }
        seen.push(specifier.to_string());
        for target in map_entry(owner.field("imports"), specifier).targets {
            if target.starts_with("./") {
                continue;
            }
            if let Some(found) = foreign_source(owner, &target, seen) {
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
    (Some(name) != owner.name.as_deref() && !restricted_child).then(|| specifier.to_string())
}

fn no_cross_package_reexports(file: &Source, facts: &Facts, r: &mut Reporter) {
    if !file.dir.active() || file.dir.wrapper {
        return;
    }
    let Some(owner) = &file.dir.owner else { return };
    for statement in &facts.statements {
        let Some(source) = &statement.source else {
            continue;
        };
        if statement.exports_nothing {
            continue;
        }
        if let Some(specifier) = foreign_source(owner, source.value, &mut Vec::new()) {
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
        if let Some(specifier) = foreign_source(owner, source, &mut Vec::new()) {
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

fn public_entrypoints(file: &Source, facts: &Facts, r: &mut Reporter) {
    let dir = file.dir;
    if !dir.active() {
        return;
    }
    let entry = file.name.starts_with('+') || dir.public;
    for statement in &facts.statements {
        if statement.kind == StmtKind::ExportAll && !dir.wrapper {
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
        // Only `export … from` has a source.
        let Some(source) = &statement.source else {
            r.report(
                "public-entrypoints",
                "implementationInEntrypoint",
                "Public + entrypoints must contain only re-exports; move implementation into another module.".to_string(),
                statement.start,
                statement.end,
            );
            continue;
        };
        let specifier = source.value;
        if !specifier.starts_with('#') && (!dir.wrapper || relative_specifier(specifier)) {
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

fn generated_files(file: &Source, facts: &Facts, r: &mut Reporter) {
    if !file.dir.active() {
        return;
    }
    let name = file.name;
    let notice = crate::generated::has_generated_notice(file.text);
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

fn location_rules(file: &Source, facts: &Facts, r: &mut Reporter) {
    let dir = file.dir;
    let (start, end) = (facts.program_start, facts.program_end);
    // flat-package-files
    if dir.in_packages && !dir.ignored {
        if !dir.managed {
            r.report(
                "flat-package-files",
                "missingPackage",
                "Source under packages/ must belong to a Flatcap package with its own package.json.".to_string(),
                start,
                end,
            );
        } else if !(dir.src || dir.test || dir.public || dir.relative.is_empty()) {
            r.report(
                "flat-package-files",
                "nestedPackageFile",
                format!(
                    "Flatcap code must live beside package.json; move {}/{} into its own package.",
                    dir.relative, file.name
                ),
                start,
                end,
            );
        }
    }
    if let Some(owner) = dir.owner.as_ref().filter(|_| dir.active()) {
        let name = owner.name.as_deref().unwrap_or("null");
        // package-name
        if !is_reverse_dns_name(owner.name.as_deref().unwrap_or("")) {
            r.report(
                "package-name",
                "invalidPackageName",
                format!("{name} is not a scoped Flatcap reverse-DNS package name."),
                start,
                end,
            );
        }
        // package-name-matches-path
        let expected = dir.root.expected_name(&owner.dir);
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
    // component-packages
    if dir.component_source && (file.name.ends_with(".ts") || file.name.ends_with(".tsx")) {
        r.report(
            "component-packages",
            "componentSource",
            format!(
                "{}: move the component source into a workspace subpackage.",
                dir.root.relative(file.path)
            ),
            start,
            end,
        );
    }
}

pub fn check_source(file: &Source, facts: &Facts) -> Vec<Diagnostic> {
    let mut reporter = Reporter { out: Vec::new() };
    location_rules(file, facts, &mut reporter);
    specifier_rules(file, facts, &mut reporter);
    private_script_rules(file, facts, &mut reporter);
    no_cross_package_reexports(file, facts, &mut reporter);
    public_entrypoints(file, facts, &mut reporter);
    generated_files(file, facts, &mut reporter);
    reporter.out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins() {
        assert!(NODE_BUILTINS.is_sorted());
        for name in ["fs", "node:fs", "fs/promises", "node:test", "zlib"] {
            assert!(is_builtin(name), "{name}");
        }
        for name in ["test", "sqlite", "node:nothing", "lodash"] {
            assert!(!is_builtin(name), "{name}");
        }
    }
}
