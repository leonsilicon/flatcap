//! Which package is in which slice of the generated crate (README, "Several crates").
//!
//! With `split` and a number of slices, the packages are in several crates for Cargo, so that a change compiles only the slices that have
//! it or use it. The groups are saved in flatcap.lock: packages that moved between slices whenever one is added
//! would have Cargo compile them all again, and every checkout and cache has to agree.
//!
//! Slices have an order, and a package is never in an earlier one than what it uses. So they cannot use each other,
//! whatever packages list later: a package that lists one of a later slice goes there itself until the next grouping.

use crate::graph::components;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

pub const LOCK_FILE: &str = "flatcap.lock";

/// The packages of each slice, by module, and how many slices were asked for.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Lock {
    pub wanted: usize,
    pub slices: Vec<Vec<String>>,
}

impl Lock {
    pub fn parse(text: &str) -> Option<Lock> {
        let table: toml::Table = text.parse().ok()?;
        let wanted = usize::try_from(table.get("slices")?.as_integer()?).ok()?;
        let slices = table.get("slice")?.as_array()?.iter().map(|slice| {
            let packages = slice.get("packages")?.as_array()?.iter();
            packages
                .map(|name| name.as_str().map(str::to_owned))
                .collect()
        });
        Some(Lock {
            wanted,
            slices: slices.collect::<Option<_>>()?,
        })
    }

    pub fn text(&self, notice: &str) -> String {
        let mut out = format!(
            "# {notice}. Commit it, so that every checkout has the same slices.\n# `flatcap generate --regroup` groups the packages again.\nslices = {}\n",
            self.wanted
        );
        for packages in &self.slices {
            out.push_str("\n[[slice]]\npackages = [\n");
            for name in packages {
                out.push_str(&format!("  \"{name}\",\n"));
            }
            out.push_str("]\n");
        }
        out
    }
}

/// The packages that use each other and so have to stay together, each group after those that it uses, and which groups
/// each uses.
struct Groups {
    members: Vec<Vec<usize>>,
    uses: Vec<BTreeSet<usize>>,
}

impl Groups {
    fn of(uses: &[Vec<usize>]) -> Groups {
        let members = components(uses);
        let mut group = vec![0; uses.len()];
        for (index, packages) in members.iter().enumerate() {
            for package in packages {
                group[*package] = index;
            }
        }
        let below = members.iter().enumerate().map(|(index, packages)| {
            let used = packages.iter().flat_map(|package| &uses[*package]);
            let used = used.map(|used| group[*used]);
            used.filter(|used| *used != index).collect()
        });
        Groups {
            uses: below.collect(),
            members,
        }
    }
}

/// The slice of each package, by the saved groups. A package that is not in them goes to the first slice that uses it,
/// or to the last one, where a change to it has the least to compile again.
pub fn place(uses: &[Vec<usize>], modules: &[&str], lock: &Lock) -> Vec<usize> {
    let saved: BTreeMap<&str, usize> = lock
        .slices
        .iter()
        .enumerate()
        .flat_map(|(slice, names)| names.iter().map(move |name| (name.as_str(), slice)))
        .collect();
    let groups = Groups::of(uses);
    let last = lock.slices.len().saturating_sub(1);
    let mut slices: Vec<Option<usize>> = groups
        .members
        .iter()
        .map(|members| {
            let members = members.iter();
            members
                .filter_map(|at| saved.get(modules[*at]))
                .max()
                .copied()
        })
        .collect();
    // Those that use a group come after it.
    let mut first_user = vec![last; slices.len()];
    for group in (0..slices.len()).rev() {
        let slice = *slices[group].get_or_insert(first_user[group]);
        for used in &groups.uses[group] {
            first_user[*used] = first_user[*used].min(slice);
        }
    }
    let mut placed: Vec<usize> = Vec::with_capacity(slices.len());
    let mut out = vec![0; uses.len()];
    for (group, slice) in slices.into_iter().enumerate() {
        let used = groups.uses[group].iter().map(|used| placed[*used]);
        let slice = used.max().max(slice).unwrap_or(last);
        placed.push(slice);
        for package in &groups.members[group] {
            out[*package] = slice;
        }
    }
    out
}

/// A set of small numbers.
#[derive(Clone, PartialEq)]
struct Bits(Vec<u64>);

impl Bits {
    fn new(size: usize) -> Bits {
        Bits(vec![0; size.div_ceil(64)])
    }

    fn insert(&mut self, at: usize) {
        self.0[at / 64] |= 1 << (at % 64);
    }

    fn has(&self, at: usize) -> bool {
        self.0[at / 64] >> (at % 64) & 1 == 1
    }

    fn extend(&mut self, other: &Bits) {
        for (own, other) in self.0.iter_mut().zip(&other.0) {
            *own |= other;
        }
    }

    fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().enumerate().flat_map(|(at, word)| {
            let mut word = *word;
            std::iter::from_fn(move || {
                let bit = (word != 0).then(|| word.trailing_zeros() as usize)?;
                word &= word - 1;
                Some(at * 64 + bit)
            })
        })
    }
}

/// Slices while they are being joined. One that went into another is empty.
struct Joining {
    size: Vec<u64>,
    members: Vec<Vec<usize>>,
    uses: Vec<BTreeSet<usize>>,
    users: Vec<BTreeSet<usize>>,
    /// The slices that use each, directly or not, and that each uses, itself included.
    above: Vec<Bits>,
    below: Vec<Bits>,
    /// Those that are left, each after those that it uses.
    order: Vec<usize>,
}

impl Joining {
    /// Works out the order, and what is above and below each slice.
    fn follow(&mut self) {
        let count = self.size.len();
        let mut open: Vec<usize> = self.uses.iter().map(BTreeSet::len).collect();
        let mut ready: BTreeSet<usize> = (0..count)
            .filter(|at| open[*at] == 0 && !self.members[*at].is_empty())
            .collect();
        self.order.clear();
        while let Some(next) = ready.pop_first() {
            self.order.push(next);
            for user in &self.users[next] {
                open[*user] -= 1;
                if open[*user] == 0 {
                    ready.insert(*user);
                }
            }
        }
        let closure = |order: &mut dyn Iterator<Item = &usize>, next: &[BTreeSet<usize>]| {
            let mut out = vec![Bits::new(count); count];
            for at in order {
                let mut all = Bits::new(count);
                all.insert(*at);
                for other in &next[*at] {
                    all.extend(&out[*other]);
                }
                out[*at] = all;
            }
            out
        };
        self.below = closure(&mut self.order.iter(), &self.uses);
        self.above = closure(&mut self.order.iter().rev(), &self.users);
    }

    fn weight(&self, slices: &Bits) -> u64 {
        slices.iter().map(|at| self.size[at]).sum()
    }

    /// Whether one of two slices uses the other through a third, so that together they would use each other.
    fn between(&self, a: usize, b: usize) -> bool {
        let (low, high) = match (self.above[a].has(b), self.above[b].has(a)) {
            (true, _) => (a, b),
            (_, true) => (b, a),
            _ => return false,
        };
        let mut used = self.uses[high].iter();
        used.any(|used| *used != low && self.above[low].has(*used))
    }

    /// How much more a change compiles again once two slices are one: for each byte that can change, the bytes that
    /// are compiled then and were not before.
    fn cost(&self, a: usize, b: usize) -> u128 {
        let mut above = self.above[a].clone();
        above.extend(&self.above[b]);
        let mut below = self.below[a].clone();
        below.extend(&self.below[b]);
        let more = below.iter().map(|at| {
            let known = &self.above[at].0;
            let new = above.0.iter().zip(known).map(|(all, known)| all & !known);
            let new = self.weight(&Bits(new.collect()));
            u128::from(self.size[at]) * u128::from(new)
        });
        more.sum()
    }

    fn join(&mut self, into: usize, from: usize) {
        let members = std::mem::take(&mut self.members[from]);
        self.members[into].extend(members);
        self.size[into] += std::mem::take(&mut self.size[from]);
        for used in std::mem::take(&mut self.uses[from]) {
            self.users[used].remove(&from);
            if used != into {
                self.users[used].insert(into);
                self.uses[into].insert(used);
            }
        }
        for user in std::mem::take(&mut self.users[from]) {
            self.uses[user].remove(&from);
            if user != into {
                self.uses[user].insert(into);
                self.users[into].insert(user);
            }
        }
        self.follow();
    }

    /// The smallest slice that can be part of another, with the one that this costs least.
    fn next(&self, limit: u64) -> Option<(usize, usize)> {
        let mut smallest = self.order.clone();
        smallest.sort_by_key(|at| (self.size[*at], *at));
        smallest.iter().find_map(|a| {
            let others = self.order.iter().filter(|b| {
                *b != a && self.size[*a] + self.size[**b] <= limit && !self.between(*a, **b)
            });
            let best = others.min_by_key(|b| (self.cost(*a, **b), self.size[**b], **b))?;
            Some((*best, *a))
        })
    }
}

/// Puts packages into at most `wanted` slices, each after those that it uses. More are left only where nothing can be
/// joined. `sizes` is what it takes to compile each package; the number of bytes of its files will do.
///
/// The smallest slice goes into another again and again, always into the one where a change then compiles the least
/// that it did not before.
pub fn group(uses: &[Vec<usize>], sizes: &[u64], wanted: usize) -> Vec<Vec<usize>> {
    let Groups { members, uses } = Groups::of(uses);
    let mut users = vec![BTreeSet::new(); uses.len()];
    for (at, used) in uses.iter().enumerate() {
        for used in used {
            users[*used].insert(at);
        }
    }
    let size = members.iter().map(|packages| {
        let sizes = packages.iter().map(|package| sizes[*package]);
        sizes.sum::<u64>().max(1)
    });
    let mut slices = Joining {
        size: size.collect(),
        members,
        uses,
        users,
        above: Vec::new(),
        below: Vec::new(),
        order: Vec::new(),
    };
    slices.follow();
    let total: u64 = slices.size.iter().sum();
    // One that has much more than its share would be compiled again for most changes.
    let limit = total.saturating_mul(3) / wanted.max(1) as u64;
    while slices.order.len() > wanted.max(1) {
        let Some((into, from)) = slices.next(limit).or_else(|| slices.next(u64::MAX)) else {
            break;
        };
        slices.join(into, from);
    }
    // Those that many use first, as far as their uses allow: a package that moves up then has the fewest above it.
    let heaviest = |at: &usize| Reverse(slices.weight(&slices.above[*at]));
    let mut open: Vec<usize> = slices.uses.iter().map(BTreeSet::len).collect();
    let mut left = slices.order.clone();
    let mut out = Vec::with_capacity(left.len());
    while let Some(next) = left
        .iter()
        .copied()
        .filter(|at| open[*at] == 0)
        .min_by_key(|at| (heaviest(at), *at))
    {
        left.retain(|at| *at != next);
        for user in &slices.users[next] {
            open[*user] -= 1;
        }
        let mut packages = slices.members[next].clone();
        packages.sort_unstable();
        out.push(packages);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock(slices: &[&[&str]]) -> Lock {
        Lock {
            wanted: slices.len(),
            slices: slices
                .iter()
                .map(|names| names.iter().map(|name| name.to_string()).collect())
                .collect(),
        }
    }

    /// Every package is after what it uses, or with it.
    fn assert_ordered(uses: &[Vec<usize>], slices: &[Vec<usize>]) {
        let at = |package: usize| slices.iter().position(|s| s.contains(&package)).unwrap();
        for (package, used) in uses.iter().enumerate() {
            for used in used {
                assert!(at(package) >= at(*used), "{package} is before {used}");
            }
        }
    }

    #[test]
    fn packages_that_use_each_other_stay_together() {
        // 0 -> 1 -> 2 -> 1, and 3 on its own.
        let uses = [vec![1], vec![2], vec![1], vec![]];
        assert_eq!(components(&uses), [vec![1, 2], vec![0], vec![3]]);
        let slices = group(&uses, &[1, 1, 1, 1], 4);
        assert_eq!(slices.len(), 3);
        assert!(slices.contains(&vec![1, 2]));
        assert_ordered(&uses, &slices);
    }

    #[test]
    fn a_small_package_goes_where_it_costs_least() {
        // 0 is used by 1 and 2; 3 is used by 2 alone, and is best with it.
        let uses = [vec![], vec![0], vec![0, 3], vec![]];
        let slices = group(&uses, &[100, 100, 90, 1], 3);
        assert_eq!(slices, [vec![0], vec![1], vec![2, 3]]);
    }

    #[test]
    fn slices_never_use_each_other() {
        // A chain, whose ends cannot be one slice without the middle.
        let uses = [vec![], vec![0], vec![1], vec![2]];
        for wanted in 1..=5 {
            let slices = group(&uses, &[1, 50, 50, 1], wanted);
            assert_eq!(slices.len(), wanted.min(4));
            assert_ordered(&uses, &slices);
        }
    }

    #[test]
    fn many_packages_come_down_to_the_number_asked_for() {
        // Each uses a few of those before it, by a fixed rule.
        let uses: Vec<Vec<usize>> = (0..200usize)
            .map(|at| {
                let used = [at / 2, at / 3, (at * 7) % (at + 1)];
                let used: BTreeSet<usize> = used.into_iter().filter(|used| *used < at).collect();
                used.into_iter().collect()
            })
            .collect();
        let sizes: Vec<u64> = (0..200).map(|at| 1 + (at * 37) % 101).collect();
        let slices = group(&uses, &sizes, 12);
        assert_eq!(slices.len(), 12);
        assert_eq!(slices.iter().map(Vec::len).sum::<usize>(), 200);
        assert_ordered(&uses, &slices);
        assert_eq!(slices, group(&uses, &sizes, 12));
    }

    #[test]
    fn saved_groups_stay_when_a_package_is_added() {
        let saved = lock(&[&["base"], &["middle"], &["top"]]);
        // `new` is used by `middle`, and `alone` by nothing.
        let modules = ["base", "middle", "top", "new", "alone"];
        let uses = [vec![], vec![0, 3], vec![1], vec![], vec![0]];
        assert_eq!(place(&uses, &modules, &saved), [0, 1, 2, 1, 2]);
    }

    #[test]
    fn a_new_use_moves_only_what_has_to_move() {
        let saved = lock(&[&["a", "b"], &["c"], &["d"]]);
        // `a` now uses `c`, so it goes there; `b` stays.
        let uses = [vec![2], vec![], vec![], vec![0]];
        assert_eq!(place(&uses, &["a", "b", "c", "d"], &saved), [1, 0, 1, 2]);
        // Two that use each other go to the later one.
        let uses = [vec![3], vec![], vec![], vec![0]];
        assert_eq!(place(&uses, &["a", "b", "c", "d"], &saved), [2, 0, 1, 2]);
    }

    #[test]
    fn the_lock_reads_what_it_writes() {
        let saved = lock(&[&["a", "b"], &[], &["c"]]);
        assert_eq!(Lock::parse(&saved.text("Generated")), Some(saved));
        assert_eq!(Lock::parse("slices = 2"), None);
    }
}
