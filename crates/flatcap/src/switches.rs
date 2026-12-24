//! The features of the generated crate. Each package is one, so that Cargo can compile some packages with what
//! they need and leave the rest out; so is each feature that packages declare.
//!
//! What one of them turns on can depend on the platform, which Cargo has no way to say for a feature. That part is
//! a feature of its own, such as `demo_window+android`, and the crates that apps use turn it on: Cargo does choose
//! dependencies by platform, so they have a dependency for each condition.

use crate::condition::{Condition, Platform};
use crate::crates::{section, NOTICE};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// The folder of the crates that apps use, in packagesDir.
pub const APPS: &str = "-apps";
/// The folder of the slices of the crate, in packagesDir.
pub const SLICES: &str = "-slices";

#[derive(Debug, Default)]
pub struct Items {
    /// Other features.
    pub switches: BTreeSet<String>,
    /// Outside libraries, as `dep:name`, and their features, as `name?/feature`.
    pub libraries: BTreeSet<String>,
}

/// What a feature turns on.
#[derive(Debug, Default)]
pub struct Switch {
    pub always: Items,
    pub on: BTreeMap<Condition, Items>,
}

impl Switch {
    pub fn when(&mut self, condition: Option<&Condition>) -> &mut Items {
        match condition {
            None => &mut self.always,
            Some(condition) => self.on.entry(condition.clone()).or_default(),
        }
    }
}

#[derive(Debug, Default)]
pub struct Switches {
    pub all: BTreeMap<String, Switch>,
    /// A name for each condition.
    names: BTreeMap<Condition, String>,
}

/// What is on for some packages on one platform.
#[derive(Debug, Default)]
pub struct Active {
    pub switches: BTreeSet<String>,
    /// The parts for that platform.
    pub parts: BTreeSet<String>,
}

/// Conditions that are all met, with none that follows from the others.
type Place = Vec<Condition>;

impl Switches {
    pub fn new(mut all: BTreeMap<String, Switch>) -> Switches {
        for Switch { always, on } in all.values_mut() {
            on.retain(|_, items| {
                items
                    .switches
                    .retain(|name| !always.switches.contains(name));
                items
                    .libraries
                    .retain(|name| !always.libraries.contains(name));
                !(items.switches.is_empty() && items.libraries.is_empty())
            });
        }
        let mut out = Switches {
            all,
            names: BTreeMap::new(),
        };
        let conditions = out.all.values().flat_map(|switch| switch.on.keys());
        let conditions: BTreeSet<Condition> = conditions.cloned().collect();
        for condition in conditions {
            out.name(&condition);
        }
        out
    }

    fn name(&mut self, condition: &Condition) -> String {
        if let Some(name) = self.names.get(condition) {
            return name.clone();
        }
        let slug = condition.slug();
        let taken = |name: &String| self.names.values().any(|other| other == name);
        let numbered = (2..).map(|number| format!("{slug}-{number}"));
        let mut names = std::iter::once(slug.clone()).chain(numbered);
        let name = names.find(|name| !taken(name)).unwrap_or_default();
        self.names.insert(condition.clone(), name.clone());
        name
    }

    /// The feature for what `switch` turns on under a condition.
    fn part(&self, switch: &str, condition: &Condition) -> String {
        format!("{switch}+{}", self.names[condition])
    }

    /// Every feature with what it turns on, as Cargo.toml has them.
    pub fn features(&self) -> impl Iterator<Item = (String, Vec<String>)> + '_ {
        let list = |items: &Items| -> Vec<String> {
            let both = items.switches.iter().chain(&items.libraries);
            both.cloned().collect()
        };
        self.all.iter().flat_map(move |(name, switch)| {
            let parts = switch.on.iter();
            let parts = parts.map(move |(on, items)| (self.part(name, on), list(items)));
            std::iter::once((name.clone(), list(&switch.always))).chain(parts)
        })
    }

    /// What is on once `roots` are, on a platform.
    pub fn active(&self, roots: impl IntoIterator<Item = String>, platform: &Platform) -> Active {
        let mut out = Active::default();
        let mut queue: Vec<String> = roots.into_iter().collect();
        while let Some(name) = queue.pop() {
            let Some(switch) = self.all.get(&name) else {
                continue;
            };
            if !out.switches.insert(name.clone()) {
                continue;
            }
            queue.extend(switch.always.switches.iter().cloned());
            for (condition, items) in &switch.on {
                if condition.holds(platform) {
                    out.parts.insert(self.part(&name, condition));
                    queue.extend(items.switches.iter().cloned());
                }
            }
        }
        out
    }

    /// The features that lead to something with a part for some platform.
    fn varying(&self) -> BTreeSet<&str> {
        let mut out: BTreeSet<&str> = BTreeSet::new();
        loop {
            let before = out.len();
            for (name, switch) in &self.all {
                let mut below = switch.always.switches.iter();
                if !switch.on.is_empty() || below.any(|name| out.contains(name.as_str())) {
                    out.insert(name);
                }
            }
            if out.len() == before {
                return out;
            }
        }
    }

    /// The manifests of the crates that apps use, by folder: one with every feature, and an empty one for each
    /// set of conditions that features need.
    pub fn app_crates(&mut self, app: &AppCrates) -> BTreeMap<String, String> {
        let varying: BTreeSet<String> = self.varying().into_iter().map(str::to_owned).collect();
        let mut crates: BTreeMap<Place, AppCrate> = BTreeMap::new();
        // Where a part goes that a feature has in a place: nowhere, when no platform meets both.
        let mut steps: BTreeMap<(Place, Condition), Option<Place>> = BTreeMap::new();
        let mut places: BTreeMap<Vec<usize>, Place> = BTreeMap::new();
        for condition in self.names.keys() {
            if let Some(platforms) = condition.platforms() {
                places.insert(platforms, vec![condition.clone()]);
            }
        }
        let everything = self
            .all
            .keys()
            .map(|name| (Place::new(), name.clone(), None));
        let mut queue: Vec<(Place, String, Option<Condition>)> = everything.collect();
        while let Some((place, name, condition)) = queue.pop() {
            let feature = match &condition {
                None => name.clone(),
                Some(condition) => self.part(&name, condition),
            };
            let known = crates.entry(place.clone()).or_default();
            if known.features.contains_key(&feature) {
                continue;
            }
            known.features.insert(feature.clone(), BTreeSet::new());
            let switch = &self.all[&name];
            let mut list = BTreeSet::new();
            // The crate itself turns on what follows from this, except for parts.
            if place.is_empty() || condition.is_some() {
                list.insert(format!("{}/{feature}", app.shared));
            }
            let items = match &condition {
                None => &switch.always,
                Some(condition) => &switch.on[condition],
            };
            for below in items.switches.iter().filter(|name| varying.contains(*name)) {
                list.insert(below.clone());
                queue.push((place.clone(), below.clone(), None));
            }
            let parts = switch.on.keys().filter(|_| condition.is_none());
            let parts: Vec<Condition> = parts.cloned().collect();
            for part in parts {
                let feature = self.part(&name, &part);
                let step = steps.entry((place.clone(), part.clone()));
                let step = step.or_insert_with(|| {
                    let inner = narrowed(&place, &part)?;
                    // Other conditions may come down to the same platforms.
                    let Some(platforms) = Condition::all(&inner).platforms() else {
                        return Some(inner);
                    };
                    Some(places.entry(platforms).or_insert(inner).clone())
                });
                let Some(inner) = step.clone() else {
                    continue;
                };
                if inner == place {
                    list.insert(feature);
                    queue.push((place.clone(), name.clone(), Some(part)));
                } else {
                    let slug = self.name(&Condition::all(&inner));
                    list.insert(format!("{}-{slug}/{feature}", app.name));
                    let known = crates.get_mut(&place).unwrap();
                    known.inner.insert(part.to_string(), slug);
                    queue.push((inner, name.clone(), Some(part)));
                }
            }
            let known = crates.get_mut(&place).unwrap();
            known.features.insert(feature, list);
        }
        crates
            .into_iter()
            .map(|(place, content)| {
                let slug = match place.as_slice() {
                    [] => None,
                    place => Some(self.name(&Condition::all(place))),
                };
                (
                    slug.clone().unwrap_or_default(),
                    app.manifest(slug, &content),
                )
            })
            .collect()
    }
}

/// `place` with one more condition, and without what follows from the rest; none if no platform meets them all.
fn narrowed(place: &Place, condition: &Condition) -> Option<Place> {
    let here = Condition::all(place);
    if !place.is_empty() {
        if here.excludes(condition) {
            return None;
        } else if here.implies(condition) {
            return Some(place.clone());
        }
    }
    let mut out: Place = place.clone();
    out.push(condition.given(place));
    let mut at = 0;
    while at < out.len() {
        let rest: Place = out[..at].iter().chain(&out[at + 1..]).cloned().collect();
        match !rest.is_empty() && Condition::all(&rest).implies(&out[at]) {
            true => out = rest,
            false => at += 1,
        }
    }
    out.sort();
    Some(out)
}

#[derive(Default)]
struct AppCrate {
    features: BTreeMap<String, BTreeSet<String>>,
    /// The crates for more conditions than this one's, by the condition that is added.
    inner: BTreeMap<String, String>,
}

/// What the manifests of the crates that apps use have in common.
pub struct AppCrates<'a> {
    /// The name of the crate that holds the packages.
    pub shared: &'a str,
    /// The name of the crate that apps list.
    pub name: String,
    /// `[package]` keys from the workspace.
    pub package: Map<String, Value>,
    pub lints: bool,
}

impl AppCrates<'_> {
    fn manifest(&self, slug: Option<String>, content: &AppCrate) -> String {
        let text = |text: &str| Value::String(text.to_string());
        let (name, up, library, about) = match &slug {
            None => (
                self.name.clone(),
                "",
                "-lib.rs",
                "What crates outside this folder depend on: every package is a feature.",
            ),
            Some(slug) => (
                format!("{}-{slug}", self.name),
                "../",
                "../-empty.rs",
                "Has no code: it turns on what packages need on some platforms only.",
            ),
        };
        let mut out = format!("# {NOTICE}. Do not edit.\n# {about}\n");
        let mut package = Map::from_iter([("name".to_string(), text(&name))]);
        package.extend(self.package.clone());
        section(&mut out, "[package]", &package);
        let library = Map::from_iter([("path".to_string(), text(library))]);
        section(&mut out, "[lib]", &library);
        let features = content.features.iter().map(|(name, list)| {
            let list = list.iter().map(|item| text(item)).collect();
            (name.clone(), Value::Array(list))
        });
        section(&mut out, "[features]", &features.collect());
        let depend = |path: String| {
            Value::Object(Map::from_iter([
                ("path".to_string(), text(&path)),
                ("default-features".to_string(), Value::Bool(false)),
            ]))
        };
        let shared = (self.shared.to_string(), depend(format!("{up}..")));
        section(&mut out, "[dependencies]", &Map::from_iter([shared]));
        for (condition, slug) in &content.inner {
            let header = format!("[target.'cfg({condition})'.dependencies]");
            let path = match up {
                "" => slug.clone(),
                up => format!("{up}{slug}"),
            };
            let entry = (format!("{}-{slug}", self.name), depend(path));
            section(&mut out, &header, &Map::from_iter([entry]));
        }
        if self.lints {
            let lints = Map::from_iter([("workspace".to_string(), Value::Bool(true))]);
            section(&mut out, "[lints]", &lints);
        }
        out
    }
}
