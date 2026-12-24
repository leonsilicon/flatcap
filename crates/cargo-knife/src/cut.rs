//! Which modules go into which slice.

use crate::Module;

/// Cuts modules into at most `most` parts, each of which uses only itself and the parts before it. The largest is as
/// small as the order of the modules allows, because it is the one that decides how much memory a build takes.
/// Modules that use each other stay together.
pub fn cut(modules: &[Module], most: usize) -> Vec<Vec<usize>> {
    let uses: Vec<&[usize]> = modules.iter().map(|module| &*module.uses).collect();
    let groups: Vec<(u64, Vec<usize>)> = groups(&uses)
        .into_iter()
        .map(|group| (group.iter().map(|at| modules[*at].size).sum(), group))
        .collect();
    let sizes = || groups.iter().map(|(size, _)| *size);
    // The smallest limit under which few enough parts are full.
    let mut low = sizes().max().unwrap_or(0);
    let mut high = sizes().sum::<u64>();
    while low < high {
        let limit = low + (high - low) / 2;
        match fill(sizes(), limit).last() {
            Some(last) if last + 1 > most => low = limit + 1,
            _ => high = limit,
        }
    }
    let mut parts: Vec<Vec<usize>> = vec![Vec::new()];
    for (part, (_, group)) in fill(sizes(), high).zip(&groups) {
        if part == parts.len() {
            parts.push(Vec::new());
        }
        parts[part].extend(group);
    }
    parts.iter_mut().for_each(|part| part.sort_unstable());
    parts
}

/// The part that each group goes to when none takes more than `limit`.
fn fill(sizes: impl Iterator<Item = u64>, limit: u64) -> impl Iterator<Item = usize> {
    let (mut part, mut full) = (0, 0);
    sizes.map(move |size| {
        if full + size > limit && full > 0 {
            part += 1;
            full = 0;
        }
        full += size;
        part
    })
}

/// The nodes of a graph in groups that reach each other, most of them alone, with each group after all that it leads
/// to (Tarjan). `edges` has the nodes that each node leads to.
pub fn groups<E: AsRef<[usize]>>(edges: &[E]) -> Vec<Vec<usize>> {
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
            if let Some(&target) = edges[node].as_ref().get(*edge) {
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
