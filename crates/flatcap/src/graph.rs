//! The checks of the package graph as a whole: `no-dependency-cycles` and
//! `no-needlessly-public-packages`.

use crate::crates::cargo_dependency_names;
use crate::disk::{read_text, PackageInfo};
use crate::layout::{all_files, trim_slashes, under_prefix};
use crate::manifest::DEPENDENCY_FIELDS;
use crate::paths::*;
use crate::rust::{normalize_crate_lib_name, RootEntry, Scan};
use crate::workspace::{has_code_extension, package_name, Root};
use crate::{finding_about, Finding};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The fields whose packages a package needs to run. A cycle through `devDependencies` is a package
/// and its tests' helpers, which nothing has to load in order. Rust's `dev-dependencies` do count: unit tests are
/// part of the package's own crate, so with such a cycle the packages cannot be crates of their own.
const RUNTIME_FIELDS: [&str; 3] = ["dependencies", "peerDependencies", "optionalDependencies"];
const CARGO_TABLES: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];

pub const CYCLES: &str = "no-dependency-cycles";
pub const PUBLIC: &str = "no-needlessly-public-packages";
pub const RULES: [&str; 2] = [CYCLES, PUBLIC];

/// Packages that depend on each other, each cycle at one package's package.json.
pub fn dependency_cycles(root: &Root, packages: &[Arc<PackageInfo>]) -> Vec<Finding> {
    let mut findings: Vec<Finding> = cycles_through(root, packages, |manifest| {
        dependency_names(manifest, &RUNTIME_FIELDS).collect()
    })
    .into_iter()
    .map(|cycle| cycle.finding(root, packages, SHARE))
    .collect();
    if root.settings.shared_crate.is_some() {
        // Rust and TypeScript are loaded apart, so a cycle needs both of its directions in one of them.
        let code = cycles_through(root, packages, |manifest| {
            cargo_dependency_names(manifest, false)
        });
        let tests = cycles_through(root, packages, |manifest| {
            cargo_dependency_names(manifest, true)
        });
        // A cycle in the code is also one with the tests, and is reported once.
        let tests = tests.iter().filter(|cycle| {
            !code
                .iter()
                .any(|other| cycle.group.contains(&other.group[0]))
        });
        findings.extend(tests.map(|cycle| cycle.finding(root, packages, MOVE_TESTS)));
        findings.extend(
            code.iter()
                .map(|cycle| cycle.finding(root, packages, SHARE)),
        );
    }
    findings
}

const SHARE: &str = "Move what they share into a package of its own, or merge them.";
const MOVE_TESTS: &str = "Only their tests close the cycle, through dev-dependencies: move those tests to the package that uses the others, or what they need into a package that uses none of these.";

/// Packages that all reach each other, and the shortest cycle among them.
struct Cycle {
    group: Vec<usize>,
    shortest: Vec<usize>,
}

impl Cycle {
    fn finding(&self, root: &Root, packages: &[Arc<PackageInfo>], advice: &str) -> Finding {
        let path = self
            .shortest
            .iter()
            .chain(self.shortest.first())
            .map(|index| packages[*index].name.as_deref().unwrap_or("null"))
            .collect::<Vec<_>>()
            .join(" -> ");
        let message = if self.group.len() == self.shortest.len() {
            format!("these packages depend on each other: {path}. {advice}")
        } else {
            format!(
                "{} packages depend on each other in cycles; the shortest is {path}. {advice}",
                self.group.len()
            )
        };
        finding(
            root,
            CYCLES,
            "dependencyCycle",
            &packages[self.shortest[0]],
            message,
        )
    }
}

fn finding(
    root: &Root,
    rule: &str,
    message_id: &str,
    package: &PackageInfo,
    message: String,
) -> Finding {
    let manifest = root.relative(&package.dir.join("package.json"));
    let message = format!("{manifest}: {message}");
    finding_about(root, &manifest, rule, message_id, message)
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

fn cycles_through(
    root: &Root,
    packages: &[Arc<PackageInfo>],
    listed_in: impl Fn(&Value) -> Vec<&str>,
) -> Vec<Cycle> {
    let by_name = names(packages);
    let allowed: Vec<bool> = packages
        .iter()
        .map(|p| {
            listed(
                &root.settings.allow_dependency_cycles,
                &relative(&root.packages, &p.dir),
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
        .into_iter()
        .map(|group| Cycle {
            shortest: shortest_cycle(&edges, &group),
            group,
        })
        .collect()
}

/// The groups of two or more nodes that all reach each other, each sorted.
pub(crate) fn cyclic_groups(edges: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let mut groups = components(edges);
    groups.retain(|group| group.len() > 1);
    groups.sort();
    groups
}

/// The groups of nodes that all reach each other (Tarjan's algorithm, without recursion), each sorted and after the
/// groups that it reaches. A node that reaches itself through no other is a group of its own.
pub(crate) fn components(edges: &[Vec<usize>]) -> Vec<Vec<usize>> {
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
                group.sort_unstable();
                groups.push(group);
            }
        }
    }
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
pub fn needlessly_public(root: &Root, scan: &Scan) -> Vec<Finding> {
    let packages = &scan.packages;
    let users = package_users(root, scan);
    let dirs: BTreeMap<&Path, usize> = packages
        .iter()
        .enumerate()
        .map(|(index, info)| (info.dir.as_path(), index))
        .collect();
    let mut findings = Vec::new();
    let mut reported: Vec<&Path> = Vec::new();
    // Parents sort before what they hold, and marking a folder protects everything inside it, so only
    // the outermost package of a tree is reported.
    for (&dir, &index) in &dirs {
        let key = relative(&root.packages, dir);
        let parts: Vec<&str> = segments(&key).collect();
        let Some(parent) = dir
            .parent()
            .and_then(|p| dirs.get(p))
            .map(|i| &packages[*i])
        else {
            continue;
        };
        let already_restricted = parts.iter().any(|s| s.starts_with(['_', '+', '@']));
        if already_restricted
            || listed(&root.settings.public_packages, &key)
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
                inside(&parent.dir, user) && !root.detached(user)
            });
        if !contained || !used {
            continue;
        }
        let info = &packages[index];
        reported.push(dir);
        let folder = parts.last().unwrap();
        findings.push(finding(
            root,
            PUBLIC,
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
fn package_users(root: &Root, scan: &Scan) -> Vec<BTreeSet<PathBuf>> {
    let packages = &scan.packages;
    let by_name = names(packages);
    let by_dir: HashMap<&Path, usize> = packages
        .iter()
        .enumerate()
        .map(|(index, info)| (info.dir.as_path(), index))
        .collect();
    let mut users = vec![BTreeSet::new(); packages.len()];
    let files = all_files(root);
    let mut manifests: BTreeSet<PathBuf> = packages.iter().map(|p| p.dir.clone()).collect();
    manifests.extend(
        files
            .iter()
            .filter(|file| matches!(file.rsplit('/').next(), Some("package.json" | "Cargo.toml")))
            .filter_map(|file| Some(root.dir.join(file).parent()?.to_path_buf())),
    );
    for dir in &manifests {
        let own = root.disk.package(dir);
        // The root lists packages to install them or link their scripts, which is not using them.
        let manifest = own.manifest.as_ref().filter(|_| *dir != root.dir);
        if let Some(manifest) = manifest {
            for name in dependency_names(manifest, &DEPENDENCY_FIELDS)
                .chain(cargo_dependency_names(manifest, true))
            {
                if let Some(target) = by_name.get(name) {
                    users[*target].insert(dir.clone());
                }
            }
        }
        if let Some(cargo) = root.disk.cargo(dir) {
            for target in crate_dependencies(scan, &cargo.table) {
                if let Some(target) = by_dir.get(target.as_path()) {
                    users[*target].insert(dir.clone());
                }
            }
        }
    }
    // A package that one of the root's own files names, such as vite.config.ts, is used by the root.
    for file in &files {
        let path = root.dir.join(file);
        let owned_by_root = path
            .ancestors()
            .skip(1)
            .find(|dir| manifests.contains(*dir))
            .is_none_or(|dir| dir == root.dir);
        if !owned_by_root || !has_code_extension(file) {
            continue;
        }
        read_text(&path, |text| {
            for quoted in text.split(['"', '\'', '`']) {
                if quoted.starts_with(&root.scope_prefix) {
                    if let Some(target) = by_name.get(package_name(quoted)) {
                        users[*target].insert(root.dir.clone());
                    }
                }
            }
        });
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
