//! Platform conditions as Cargo takes them: `cfg(target_os = "android")`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::LazyLock;
use syn::punctuated::Punctuated;
use syn::{Expr, ExprLit, Lit, Meta, Token};

/// What rustc says about a platform: names such as `unix`, and pairs such as `target_os = "macos"`.
pub type Platform = BTreeSet<(String, Option<String>)>;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Condition {
    Is(String, Option<String>),
    Not(Box<Condition>),
    All(Vec<Condition>),
    Any(Vec<Condition>),
}

/// The platform that `rustc --print cfg` describes.
pub fn read_platform(text: &str) -> Platform {
    let lines = text.lines().map(|line| match line.split_once('=') {
        Some((name, value)) => (name.to_string(), Some(value.trim_matches('"').to_string())),
        None => (line.to_string(), None),
    });
    lines.collect()
}

/// The keys that have one value on any platform, in the order of platforms.txt.
const SINGLE: [&str; 7] = [
    "target_os",
    "target_arch",
    "target_vendor",
    "target_env",
    "target_abi",
    "target_endian",
    "target_pointer_width",
];

/// The platforms that Rust has.
static PLATFORMS: LazyLock<Vec<Platform>> = LazyLock::new(|| {
    let lines = include_str!("platforms.txt").lines();
    let lines = lines.filter(|line| !line.starts_with('#'));
    lines
        .map(|line| {
            let words: Vec<&str> = line.split(' ').collect();
            let mut out = Platform::new();
            for (key, value) in SINGLE.iter().zip(&words) {
                let value = if *value == "-" { "" } else { value };
                out.insert((key.to_string(), Some(value.to_string())));
            }
            for family in words[SINGLE.len()].split('+') {
                out.insert(("target_family".to_string(), Some(family.to_string())));
                if family == "unix" || family == "windows" {
                    out.insert((family.to_string(), None));
                }
            }
            out
        })
        .collect()
});

impl Condition {
    /// Reads `cfg(…)`.
    pub fn parse(text: &str) -> Option<Condition> {
        match Condition::read(&syn::parse_str(text).ok()?)? {
            (name, Some(mut list)) if name == "cfg" && list.len() == 1 => list.pop(),
            _ => None,
        }
    }

    /// A predicate's name, and what is in its parentheses.
    fn read(meta: &Meta) -> Option<(String, Option<Vec<Condition>>)> {
        let name = meta.path().get_ident()?.to_string();
        let Meta::List(list) = meta else {
            return Some((name, None));
        };
        let inner = list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated);
        let inner: Option<Vec<Condition>> = inner.ok()?.iter().map(Condition::of).collect();
        Some((name, Some(inner?)))
    }

    fn of(meta: &Meta) -> Option<Condition> {
        if let Meta::NameValue(pair) = meta {
            let Expr::Lit(ExprLit {
                lit: Lit::Str(value),
                ..
            }) = &pair.value
            else {
                return None;
            };
            let name = pair.path.get_ident()?.to_string();
            return Some(Condition::Is(name, Some(value.value())));
        }
        match Condition::read(meta)? {
            (name, None) => Some(Condition::Is(name, None)),
            (name, Some(mut list)) => match name.as_str() {
                "all" => Some(Condition::All(list)),
                "any" => Some(Condition::Any(list)),
                "not" if list.len() == 1 => Some(Condition::Not(Box::new(list.pop()?))),
                _ => None,
            },
        }
    }

    /// The condition that all of these are met.
    pub fn all<'a>(conditions: impl IntoIterator<Item = &'a Condition>) -> Condition {
        let mut all: Vec<Condition> = Vec::new();
        for condition in conditions {
            let parts = match condition {
                Condition::All(parts) => parts.clone(),
                other => vec![other.clone()],
            };
            for part in parts {
                if !all.contains(&part) {
                    all.push(part);
                }
            }
        }
        match all.len() {
            1 => all.remove(0),
            _ => Condition::All(all),
        }
    }

    pub fn holds(&self, platform: &Platform) -> bool {
        match self {
            Condition::Is(name, value) => platform.contains(&(name.clone(), value.clone())),
            Condition::Not(inner) => !inner.holds(platform),
            Condition::All(list) => list.iter().all(|inner| inner.holds(platform)),
            Condition::Any(list) => list.iter().any(|inner| inner.holds(platform)),
        }
    }

    fn names(&self, out: &mut Platform) {
        match self {
            Condition::Is(name, value) => {
                out.insert((name.clone(), value.clone()));
            }
            Condition::Not(inner) => inner.names(out),
            Condition::All(list) | Condition::Any(list) => {
                list.iter().for_each(|inner| inner.names(out));
            }
        }
    }

    /// Whether `other` is met wherever this one is.
    pub fn implies(&self, other: &Condition) -> bool {
        !somewhere(&[self, other], |platform| {
            self.holds(platform) && !other.holds(platform)
        })
    }

    /// Whether no platform meets both.
    pub fn excludes(&self, other: &Condition) -> bool {
        !somewhere(&[self, other], |platform| {
            self.holds(platform) && other.holds(platform)
        })
    }

    /// The platforms of platforms.txt where this is met, when nothing else decides that.
    pub fn platforms(&self) -> Option<Vec<usize>> {
        let mut names = Platform::new();
        self.names(&mut names);
        let known = names.iter().all(is_known);
        let met = PLATFORMS.iter().enumerate();
        let met = met.filter(|(_, platform)| self.holds(platform));
        known.then(|| met.map(|(index, _)| index).collect())
    }

    /// The same condition for a platform that meets `others`, without what those settle.
    pub fn given(&self, others: &[Condition]) -> Condition {
        let others = Condition::All(others.to_vec());
        self.after(&others)
    }

    fn after(&self, others: &Condition) -> Condition {
        let of = |mut list: Vec<Condition>, join: fn(Vec<Condition>) -> Condition| match list.len()
        {
            1 => list.remove(0),
            _ => join(list),
        };
        match self {
            Condition::Any(list) => {
                let open = list.iter().filter(|inner| !others.excludes(inner));
                of(
                    open.map(|inner| inner.after(others)).collect(),
                    Condition::Any,
                )
            }
            Condition::All(list) => {
                let open = list.iter().filter(|inner| !others.implies(inner));
                of(
                    open.map(|inner| inner.after(others)).collect(),
                    Condition::All,
                )
            }
            _ => self.clone(),
        }
    }

    /// A short name for it: `android`, `not-wasm32`.
    pub fn slug(&self) -> String {
        let words = |list: &[Condition]| -> String {
            let list: Vec<String> = list.iter().map(Condition::slug).collect();
            list.join("-")
        };
        match self {
            Condition::Is(name, value) => value
                .as_ref()
                .unwrap_or(name)
                .replace(|c: char| !c.is_ascii_alphanumeric() && c != '_', "-"),
            Condition::Not(inner) => format!("not-{}", inner.slug()),
            Condition::All(list) => words(list),
            Condition::Any(list) => format!("any-{}", words(list)),
        }
    }
}

impl fmt::Display for Condition {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let list = |list: &[Condition]| -> String {
            let list: Vec<String> = list.iter().map(Condition::to_string).collect();
            list.join(", ")
        };
        match self {
            Condition::Is(name, None) => f.write_str(name),
            Condition::Is(name, Some(value)) => write!(f, "{name} = {value:?}"),
            Condition::Not(inner) => write!(f, "not({inner})"),
            Condition::All(parts) => write!(f, "all({})", list(parts)),
            Condition::Any(parts) => write!(f, "any({})", list(parts)),
        }
    }
}

/// Whether platforms.txt decides what a name in a condition is.
fn is_known(name: &(String, Option<String>)) -> bool {
    matches!(name, (name, None) if name == "unix" || name == "windows")
        || PLATFORMS.iter().any(|platform| platform.contains(name))
}

/// Whether some platform passes `test`: one that Rust has, with every way to set the other names in the conditions,
/// such as `target_feature = "neon"` or the name of a system that Rust does not have.
fn somewhere(conditions: &[&Condition], test: impl Fn(&Platform) -> bool) -> bool {
    let mut names = Platform::new();
    conditions.iter().for_each(|c| c.names(&mut names));
    // A key with one value is one choice among its values and the platform's own. The rest are each there or not.
    let mut choices: BTreeMap<(String, Option<String>), Vec<(String, Option<String>)>> =
        BTreeMap::new();
    for name in names.into_iter().filter(|name| !is_known(name)) {
        let group = match SINGLE.contains(&name.0.as_str()) {
            true => (name.0.clone(), None),
            false => name.clone(),
        };
        choices.entry(group).or_default().push(name);
    }
    let choices: Vec<Vec<_>> = choices.into_values().collect();
    let count = choices
        .iter()
        .try_fold(1usize, |all, one| all.checked_mul(one.len() + 1));
    let Some(count) = count.filter(|count| *count <= 1 << 10) else {
        return true;
    };
    (0..count).any(|number| {
        let mut rest = number;
        let mut chosen = Vec::new();
        for choice in &choices {
            chosen.extend(choice.get(rest % (choice.len() + 1)));
            rest /= choice.len() + 1;
        }
        if chosen.is_empty() {
            return PLATFORMS.iter().any(&test);
        }
        PLATFORMS.iter().any(|platform| {
            let mut platform = platform.clone();
            for name in &chosen {
                if SINGLE.contains(&name.0.as_str()) {
                    platform.retain(|(key, _)| *key != name.0);
                }
                platform.insert((*name).clone());
            }
            test(&platform)
        })
    })
}

#[cfg(test)]
mod tests {
    use super::{read_platform, Condition, PLATFORMS, SINGLE};

    fn c(text: &str) -> Condition {
        Condition::parse(&format!("cfg({text})")).unwrap()
    }

    #[test]
    fn conditions_read_and_print_the_same() {
        let text = r#"any(target_os = "macos", all(not(unix), target_arch = "wasm32"))"#;
        assert_eq!(c(text).to_string(), text);
        assert_eq!(c(r#"target_os="ios""#), c(r#"target_os  = "ios""#));
        assert_eq!(c(text).slug(), "any-macos-not-unix-wasm32");
        for wrong in ["x86_64-pc-windows-msvc", "cfg(a, b)", "cfg(not())", "unix"] {
            assert_eq!(Condition::parse(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn conditions_are_compared_by_the_platforms_that_meet_them() {
        let (mac, android) = (c(r#"target_os = "macos""#), c(r#"target_os = "android""#));
        assert!(mac.excludes(&android));
        assert!(mac.implies(&c(
            r#"all(unix, target_vendor = "apple", not(target_arch = "wasm32"))"#
        )));
        assert!(mac.implies(&c(r#"any(target_os = "macos", windows)"#)));
        assert!(!c(r#"any(target_os = "macos", windows)"#).implies(&mac));
        assert!(!android.excludes(&c(r#"target_arch = "aarch64""#)));
        assert_eq!(
            c("windows").platforms(),
            c(r#"target_family = "windows""#).platforms()
        );
        // Anything else can be set on any platform, and there may be one that Rust does not have.
        let neon = c(r#"target_feature = "neon""#);
        assert!(!mac.implies(&neon) && !mac.excludes(&neon));
        assert_eq!(neon.platforms(), None);
        let own = c(r#"target_os = "mine""#);
        assert!(own.excludes(&mac) && !own.excludes(&c("unix")));
    }

    #[test]
    fn a_condition_loses_what_others_settle() {
        let text =
            r#"any(target_os = "macos", all(target_os = "android", target_arch = "aarch64"))"#;
        let android = c(r#"target_os = "android""#);
        let left = c(text).given(&[android.clone()]);
        assert_eq!(left.to_string(), r#"target_arch = "aarch64""#);
        assert_eq!(c(text).given(&[c("unix")]), c(text));
        assert_eq!(Condition::all([&android, &android]), android);
    }

    #[test]
    fn the_platforms_include_this_one() {
        let output = std::process::Command::new("rustc")
            .args(["--print", "cfg"])
            .output()
            .unwrap();
        let mut here = read_platform(&String::from_utf8_lossy(&output.stdout));
        here.retain(|(key, _)| {
            SINGLE.contains(&key.as_str())
                || ["target_family", "unix", "windows"].contains(&key.as_str())
        });
        assert!(PLATFORMS.contains(&here), "{here:?}");
    }
}
