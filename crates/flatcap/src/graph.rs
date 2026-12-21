//! The checks of the package graph as a whole: `no-dependency-cycles` and
//! `no-needlessly-public-packages`.

use crate::crates::cargo_dependency_names;
use crate::layout::{repository_files, trim_slashes, under_prefix};
use crate::paths::*;
use crate::rules::Diagnostic;
use crate::rust::{normalize_crate_lib_name, package_path_key, read_cargo, RootEntry, Scan};
use crate::workspace::{has_code_extension, read_manifest, relative_path, Env, PackageInfo};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The fields whose packages a package needs to run. A cycle through `devDependencies` is a package
/// and its tests' helpers, which nothing has to load in order.
const RUNTIME_FIELDS: [&str; 3] = ["dependencies", "peerDependencies", "optionalDependencies"];
const CARGO_TABLES: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];

/// Both rules' findings about the workspace, each at a package's package.json.
pub fn workspace_findings(env: &Env, scan: &Scan) -> Vec<Diagnostic> {
    let mut findings = dependency_cycles(env, &scan.packages, |manifest| {
        dependency_names(manifest, &RUNTIME_FIELDS).collect()
    });
    if env.settings.crates_dir.is_some() {
        // Rust and TypeScript are loaded apart, so a cycle needs both of its directions in one of them.
        findings.extend(dependency_cycles(env, &scan.packages, |manifest| {
            cargo_dependency_names(manifest, false)
        }));
    }
    findings.extend(needlessly_public(env, scan));
    findings
}

fn finding(
    env: &Env,
    rule: &'static str,
    message_id: &'static str,
    package: &PackageInfo,
    message: String,
) -> Diagnostic {
    let manifest = env.relative_to_root(&package.dir.join("package.json"));
    Diagnostic {
        rule,
        message_id,
        message: format!("{manifest}: {message}"),
        start: 0,
        end: 0,
        subject: Some(manifest),
    }
}

/// Whether a package path is one of `paths` (relative to packagesDir) or lies below one.
fn listed(paths: &[String], key: &str) -> bool {
    paths
        .iter()
        .any(|path| under_prefix(key, &trim_slashes(path)))
}

fn names(packages: &[Arc<PackageInfo>]) -> HashMap<&str, usize> {
    packages
        .iter()
        .enumerate()
        .filter_map(|(index, info)| Some((info.name.as_deref()?, index)))
        .collect()
}

/// The keys of a manifest's dependency fields.
fn dependency_names<'a>(
    manifest: &'a Value,
    fields: &'a [&'a str],
) -> impl Iterator<Item = &'a str> {
    fields
        .iter()
        .filter_map(|field| manifest.get(field)?.as_object())
        .flat_map(|map| map.keys().map(String::as_str))
}

fn dependency_cycles(
    env: &Env,
    packages: &[Arc<PackageInfo>],
    listed_in: impl Fn(&Value) -> Vec<&str>,
) -> Vec<Diagnostic> {
    let by_name = names(packages);
    let allowed: Vec<bool> = packages
        .iter()
        .map(|p| {
            listed(
                &env.settings.allow_dependency_cycles,
                &package_path_key(env, &p.dir),
            )
        })
        .collect();
    let edges: Vec<Vec<usize>> = packages
        .iter()
        .enumerate()
        .map(|(index, info)| {
            let Some(manifest) = info.manifest.as_ref().filter(|_| !allowed[index]) else {
                return Vec::new();
            };
            let targets: BTreeSet<usize> = listed_in(manifest)
                .into_iter()
                .filter_map(|name| by_name.get(name).copied())
                .filter(|target| *target != index && !allowed[*target])
                .collect();
            targets.into_iter().collect()
        })
        .collect();
    cyclic_groups(&edges)
        .iter()
        .map(|group| {
            let cycle = shortest_cycle(&edges, group);
            let name = |index: usize| packages[index].name.as_deref().unwrap_or("null");
            let path = cycle
                .iter()
                .chain(cycle.first())
                .map(|index| name(*index))
                .collect::<Vec<_>>()
                .join(" -> ");
            let message = if group.len() == cycle.len() {
                format!("these packages depend on each other: {path}. Move what they share into a package of its own, or merge them.")
            } else {
                format!("{} packages depend on each other in cycles; the shortest is {path}. Move what they share into a package of its own, or merge them.", group.len())
            };
            finding(env, "no-dependency-cycles", "dependencyCycle", &packages[cycle[0]], message)
        })
        .collect()
}

/// The groups of two or more nodes that all reach each other (Tarjan's algorithm, without recursion),
/// each sorted.
pub(crate) fn cyclic_groups(edges: &[Vec<usize>]) -> Vec<Vec<usize>> {
    const UNSEEN: usize = usize::MAX;
    let mut order = vec![UNSEEN; edges.len()];
    let mut low = vec![0; edges.len()];
    let mut open = vec![false; edges.len()];
    let mut stack = Vec::new();
    let mut next = 0;
    let mut groups = Vec::new();
    for start in 0..edges.len() {
        if order[start] != UNSEEN {
            continue;
        }
        let mut path = vec![(start, 0)];
        while let Some((node, edge)) = path.last_mut() {
            let node = *node;
            if *edge == 0 {
                order[node] = next;
                low[node] = next;
                next += 1;
                stack.push(node);
                open[node] = true;
            }
            if let Some(&target) = edges[node].get(*edge) {
                *edge += 1;
                if order[target] == UNSEEN {
                    path.push((target, 0));
                } else if open[target] {
                    low[node] = low[node].min(order[target]);
                }
                continue;
            }
            path.pop();
            if let Some((parent, _)) = path.last() {
                low[*parent] = low[*parent].min(low[node]);
            }
            if low[node] == order[node] {
                let from = stack.iter().rposition(|n| *n == node).unwrap();
                let mut group = stack.split_off(from);
                for member in &group {
                    open[*member] = false;
                }
                if group.len() > 1 {
                    group.sort_unstable();
                    groups.push(group);
                }
            }
        }
    }
    groups.sort();
    groups
}

/// The shortest cycle in a cyclic group, starting at its first node.
pub(crate) fn shortest_cycle(edges: &[Vec<usize>], group: &[usize]) -> Vec<usize> {
    let mut best: Vec<usize> = Vec::new();
    for &start in group {
        // Nodes before `start` were tried already: a shorter cycle through one of them was found then.
        let mut previous: HashMap<usize, usize> = HashMap::new();
        let mut queue = VecDeque::from([start]);
        'search: while let Some(node) = queue.pop_front() {
            for &target in &edges[node] {
                if target == start {
                    let mut cycle = vec![node];
                    while let Some(&before) = previous.get(cycle.last().unwrap()) {
                        cycle.push(before);
                    }
                    cycle.reverse();
                    if best.is_empty() || cycle.len() < best.len() {
                        best = cycle;
                    }
                    break 'search;
                }
                if target > start
                    && group.binary_search(&target).is_ok()
                    && !previous.contains_key(&target)
                {
                    previous.insert(target, node);
                    queue.push_back(target);
                }
            }
        }
        if best.len() == 2 {
            break;
        }
    }
    best
}

/// Public packages nested in a package that only packages inside that parent use.
fn needlessly_public(env: &Env, scan: &Scan) -> Vec<Diagnostic> {
    let packages = &scan.packages;
    let users = package_users(env, scan);
    let dirs: BTreeMap<&Path, usize> = packages
        .iter()
        .enumerate()
        .map(|(index, info)| (info.dir.as_path(), index))
        .collect();
    let detached = |dir: &Path| {
        inside(&env.packages, dir)
            && segments(&relative_path(&env.packages, dir))
                .iter()
                .any(|s| s.starts_with('+'))
    };
    let mut findings = Vec::new();
    let mut reported: Vec<&Path> = Vec::new();
    // Parents sort before what they hold, and marking a folder protects everything inside it, so only
    // the outermost package of a tree is reported.
    for (&dir, &index) in &dirs {
        let key = package_path_key(env, dir);
        let parts = segments(&key);
        let Some(parent) = dir
            .parent()
            .and_then(|p| dirs.get(p))
            .map(|i| &packages[*i])
        else {
            continue;
        };
        let already_restricted = parts.iter().any(|s| s.starts_with(['_', '+', '@']));
        if already_restricted
            || listed(&env.settings.public_packages, &key)
            || reported.iter().any(|outer| inside(outer, dir))
        {
            continue;
        }
        let mut used = false;
        let contained = dirs
            .range(dir..)
            .filter(|(nested, _)| inside(dir, nested))
            .flat_map(|(_, nested)| &users[*nested])
            .filter(|user| !inside(dir, user))
            .all(|user| {
                used = true;
                inside(&parent.dir, user) && !detached(user)
            });
        if !contained || !used {
            continue;
        }
        let info = &packages[index];
        reported.push(dir);
        let folder = parts.last().unwrap();
        findings.push(finding(
            env,
            "no-needlessly-public-packages",
            "couldBeInternal",
            info,
            format!(
                "only packages inside {} use {}: rename its folder to _{folder} so no other package can, or list {key} in publicPackages.",
                parent.name.as_deref().unwrap_or("null"),
                info.name.as_deref().unwrap_or("null"),
            ),
        ));
    }
    findings
}

/// For each package, the directories of the packages, apps and crates that depend on it.
fn package_users(env: &Env, scan: &Scan) -> Vec<BTreeSet<PathBuf>> {
    let packages = &scan.packages;
    let by_name = names(packages);
    let by_dir: HashMap<&Path, usize> = packages
        .iter()
        .enumerate()
        .map(|(index, info)| (info.dir.as_path(), index))
        .collect();
    let mut users = vec![BTreeSet::new(); packages.len()];
    let files = repository_files(env, &[".".to_string()]);
    let mut manifests: BTreeSet<PathBuf> = packages.iter().map(|p| p.dir.clone()).collect();
    manifests.extend(
        files
            .iter()
            .filter(|file| matches!(file.rsplit('/').next(), Some("package.json" | "Cargo.toml")))
            .filter_map(|file| Some(resolve(&env.root, file).parent()?.to_path_buf())),
    );
    for dir in &manifests {
        let own;
        let manifest = match by_dir.get(dir.as_path()) {
            Some(index) => packages[*index].manifest.as_ref(),
            // The root lists packages to install them or link their scripts, which is not using them.
            None if *dir == env.root => None,
            None => {
                own = read_manifest(dir);
                own.as_ref()
            }
        };
        if let Some(manifest) = manifest {
            for name in dependency_names(manifest, &crate::manifest::DEPENDENCY_FIELDS)
                .chain(cargo_dependency_names(manifest, true))
            {
                if let Some(target) = by_name.get(name) {
                    users[*target].insert(dir.clone());
                }
            }
        }
        if let Some(cargo) = read_cargo(&dir.join("Cargo.toml")) {
            for target in crate_dependencies(scan, &cargo) {
                if let Some(target) = by_dir.get(target.as_path()) {
                    users[*target].insert(dir.clone());
                }
            }
        }
    }
    // A package that one of the root's own files names, such as vite.config.ts, is used by the root.
    for file in &files {
        let path = resolve(&env.root, file);
        let owned_by_root = path
            .ancestors()
            .skip(1)
            .find(|dir| manifests.contains(*dir))
            .is_none_or(|dir| dir == env.root);
        if !owned_by_root || !has_code_extension(file) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for quoted in text.split(['"', '\'', '`']) {
            if quoted.starts_with(&format!("{}/", env.scope)) {
                let name = crate::workspace::package_name(quoted);
                if let Some(target) = by_name.get(name.as_str()) {
                    users[*target].insert(env.root.clone());
                }
            }
        }
    }
    users
}

/// The directories of the workspace crates a Cargo.toml's dependency tables name.
fn crate_dependencies(scan: &Scan, cargo: &toml::Table) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let targets = cargo
        .get("target")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flat_map(|table| table.values().filter_map(toml::Value::as_table));
    for table in std::iter::once(cargo).chain(targets) {
        for (key, spec) in CARGO_TABLES
            .iter()
            .filter_map(|name| table.get(*name)?.as_table())
            .flatten()
        {
            let inherited = spec.get("workspace").and_then(toml::Value::as_bool) == Some(true);
            if let Some(RootEntry::WorkspaceCrate(entry)) =
                scan.root_catalog.entries.get(key).filter(|_| inherited)
            {
                out.push(entry.package_dir.clone());
                continue;
            }
            let name = spec
                .get("package")
                .and_then(toml::Value::as_str)
                .unwrap_or(key);
            if let Some(entry) = scan
                .crate_catalog
                .index
                .get(&normalize_crate_lib_name(name))
            {
                out.push(entry.info.dir.clone());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_hold_only_nodes_that_reach_each_other() {
        // 0 -> 1 -> 2 -> 0, 2 -> 3 -> 4 -> 3, 5 -> 0
        let edges = vec![vec![1], vec![2], vec![0, 3], vec![4], vec![3], vec![0]];
        assert_eq!(cyclic_groups(&edges), vec![vec![0, 1, 2], vec![3, 4]]);
        assert!(cyclic_groups(&[vec![1, 2], vec![2], vec![]]).is_empty());
    }

    #[test]
    fn the_shortest_cycle_of_a_group_is_shown() {
        // 0 -> 1 -> 2 -> 3 -> 0 with a shortcut 2 -> 1.
        let edges = vec![vec![1], vec![2], vec![1, 3], vec![0]];
        assert_eq!(shortest_cycle(&edges, &[0, 1, 2, 3]), vec![1, 2]);
        let ring = vec![vec![1], vec![2], vec![0]];
        assert_eq!(shortest_cycle(&ring, &[0, 1, 2]), vec![0, 1, 2]);
    }
}
