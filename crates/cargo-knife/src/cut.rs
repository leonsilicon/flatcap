//! Which modules go into which slice.

/// A module of a crate's root file.
#[derive(Debug, Clone, Default)]
pub struct Module {
    /// What it takes to compile it, in any unit, such as the bytes of its files.
    pub size: u64,
    /// The modules that its code and its tests name, by index.
    pub uses: Vec<usize>,
}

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

#[cfg(test)]
mod tests {
    use super::*;

    fn modules(sizes: &[u64], uses: &[&[usize]]) -> Vec<Module> {
        let modules = sizes.iter().zip(uses);
        let modules = modules.map(|(size, uses)| Module {
            size: *size,
            uses: uses.to_vec(),
        });
        modules.collect()
    }

    #[test]
    fn a_part_uses_only_itself_and_the_parts_before_it() {
        // The last module is used by all others.
        let modules = modules(&[1, 1, 1, 1], &[&[3], &[0, 3], &[1], &[]]);
        assert_eq!(cut(&modules, 4), [[3], [0], [1], [2]]);
        assert_eq!(cut(&modules, 2), [[0, 3], [1, 2]]);
    }

    #[test]
    fn the_largest_part_is_as_small_as_the_order_allows() {
        let alone: &[usize] = &[];
        let six = modules(&[5, 1, 1, 4, 3, 3], &[alone; 6]);
        assert_eq!(cut(&six, 3), [vec![0, 1], vec![2, 3], vec![4, 5]]);
        // One module is larger than all others together: more parts would not help.
        let four = modules(&[1, 90, 1, 1], &[alone; 4]);
        assert_eq!(cut(&four, 4), [vec![0], vec![1], vec![2, 3]]);
    }

    #[test]
    fn modules_that_use_each_other_stay_together() {
        let modules = modules(&[1, 1, 1, 1], &[&[1], &[2], &[0], &[2]]);
        assert_eq!(cut(&modules, 9), [vec![0, 1, 2], vec![3]]);
    }

    #[test]
    fn there_is_always_a_part() {
        assert_eq!(cut(&[], 4), [[0; 0]]);
        let two = modules(&[1, 2], &[&[], &[0]]);
        assert_eq!(cut(&two, 1), [[0, 1]]);
        assert_eq!(cut(&two, 0), [[0, 1]]);
        assert_eq!(cut(&modules(&[0, 0], &[&[], &[0]]), 3), [[0, 1]]);
    }
}
