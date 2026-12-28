//! What a `#[cfg(…)]` predicate says about the code under it: compiled normally, compiled only for
//! tests, or not compiled at all.

use std::collections::HashSet;
use syn::punctuated::Punctuated;
use syn::{Attribute, Expr, ExprLit, Lit, Meta, Token};

/// Ordered from least to most restrictive, so nested code takes the maximum.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cfg {
    #[default]
    Live,
    /// Compiled with `--test` (or behind a predicate that names `test`): dev-dependencies may be used.
    Test,
    /// Never compiled by an ordinary build: an undeclared feature, a custom cfg, `any()`.
    Dead,
}

impl Cfg {
    pub fn and(self, other: Cfg) -> Cfg {
        self.max(other)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Truth {
    False,
    True,
    Maybe,
}

impl From<bool> for Truth {
    fn from(value: bool) -> Truth {
        if value {
            Truth::True
        } else {
            Truth::False
        }
    }
}

/// The platform predicates a target triple decides. Everything else stays undecided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Platform {
    os: &'static str,
    arch: &'static str,
    /// `target_family`, which can have several values.
    families: &'static [&'static str],
}

const UNIX: &[&str] = &["unix"];
const WINDOWS: &[&str] = &["windows"];
const WASM: &[&str] = &["wasm"];
const UNIX_AND_WASM: &[&str] = &["unix", "wasm"];

impl Platform {
    pub fn of_triple(triple: &str) -> Option<Platform> {
        let (first, rest) = triple.split_once('-')?;
        let arch = match first {
            "aarch64" | "arm64" => "aarch64",
            "x86_64" => "x86_64",
            "i686" | "i586" => "x86",
            "armv7" | "armv7a" | "thumbv7neon" | "arm" => "arm",
            "wasm32" | "wasm32v1" => "wasm32",
            "wasm64" => "wasm64",
            _ => return None,
        };
        let (os, families) = if arch.starts_with("wasm") {
            // `wasm32-unknown-unknown` is a page or any other host: rustc calls its system `unknown`.
            match rest {
                "unknown-unknown" => ("unknown", WASM),
                "none" => ("none", WASM),
                _ if rest.starts_with("wasi") => ("wasi", WASM),
                _ if rest.contains("emscripten") => ("emscripten", UNIX_AND_WASM),
                _ if rest.contains("linux") => ("linux", UNIX_AND_WASM),
                _ => return None,
            }
        } else if rest.contains("android") {
            ("android", UNIX)
        } else if rest.contains("linux") {
            ("linux", UNIX)
        } else if rest.contains("apple-darwin") {
            ("macos", UNIX)
        } else if rest.contains("apple-ios") {
            ("ios", UNIX)
        } else if rest.contains("windows") {
            ("windows", WINDOWS)
        } else {
            return None;
        };
        Some(Platform { os, arch, families })
    }

    pub fn host() -> Option<Platform> {
        let os = [
            ("android", UNIX),
            ("linux", UNIX),
            ("macos", UNIX),
            ("ios", UNIX),
            ("windows", WINDOWS),
        ]
        .into_iter()
        .find(|(os, _)| *os == std::env::consts::OS)?;
        let arch = ["aarch64", "x86_64", "x86", "arm"]
            .into_iter()
            .find(|arch| *arch == std::env::consts::ARCH)?;
        Some(Platform {
            os: os.0,
            arch,
            families: os.1,
        })
    }
}

/// What is known about a compilation: its package's features and, when asked for, its target.
#[derive(Clone, Copy)]
pub struct Env<'a> {
    pub features: &'a HashSet<String>,
    pub platform: Option<&'a Platform>,
}

/// Predicates that rustc or Cargo sets for some ordinary target or profile.
const KNOWN_KEYS: [&str; 19] = [
    "target_os",
    "target_arch",
    "target_family",
    "target_env",
    "target_abi",
    "target_endian",
    "target_pointer_width",
    "target_vendor",
    "target_feature",
    "target_has_atomic",
    "target_thread_local",
    "unix",
    "windows",
    "debug_assertions",
    "panic",
    "proc_macro",
    "overflow_checks",
    "ub_checks",
    "relocation_model",
];

fn nested(list: &syn::MetaList) -> Vec<Meta> {
    list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
        .map(|items| items.into_iter().collect())
        .unwrap_or_default()
}

fn eval(meta: &Meta, env: Env, test: bool) -> Truth {
    let name = meta
        .path()
        .get_ident()
        .map(|i| i.to_string())
        .unwrap_or_default();
    match meta {
        Meta::List(list) => {
            let items: Vec<Truth> = nested(list).iter().map(|m| eval(m, env, test)).collect();
            match name.as_str() {
                "all" => {
                    if items.contains(&Truth::False) {
                        Truth::False
                    } else if items.iter().all(|t| *t == Truth::True) {
                        Truth::True
                    } else {
                        Truth::Maybe
                    }
                }
                "any" => {
                    if items.contains(&Truth::True) {
                        Truth::True
                    } else if items.iter().all(|t| *t == Truth::False) {
                        Truth::False
                    } else {
                        Truth::Maybe
                    }
                }
                "not" => match items.first() {
                    Some(Truth::True) => Truth::False,
                    Some(Truth::False) => Truth::True,
                    _ => Truth::Maybe,
                },
                _ => Truth::Maybe,
            }
        }
        Meta::Path(_) => match name.as_str() {
            "test" => test.into(),
            family @ ("unix" | "windows") => match env.platform {
                Some(platform) => platform.families.contains(&family).into(),
                None => Truth::Maybe,
            },
            "true" => Truth::True,
            "false" => Truth::False,
            other if KNOWN_KEYS.contains(&other) => Truth::Maybe,
            _ => Truth::False,
        },
        Meta::NameValue(pair) => {
            let value = match &pair.value {
                Expr::Lit(ExprLit {
                    lit: Lit::Str(s), ..
                }) => s.value(),
                _ => return Truth::Maybe,
            };
            match name.as_str() {
                "feature" => {
                    if env.features.contains(&value) {
                        Truth::Maybe
                    } else {
                        Truth::False
                    }
                }
                key => match (key, env.platform) {
                    ("target_os", Some(platform)) => (platform.os == value).into(),
                    ("target_arch", Some(platform)) => (platform.arch == value).into(),
                    ("target_family", Some(platform)) => {
                        platform.families.contains(&value.as_str()).into()
                    }
                    _ if KNOWN_KEYS.contains(&key) => Truth::Maybe,
                    _ => Truth::False,
                },
            }
        }
    }
}

/// Whether `test` appears un-negated, as in `any(test, feature = "testing")`.
fn names_test(meta: &Meta, positive: bool) -> bool {
    match meta {
        Meta::Path(path) => positive && path.is_ident("test"),
        Meta::List(list) => {
            let positive = positive != list.path.is_ident("not");
            nested(list).iter().any(|m| names_test(m, positive))
        }
        Meta::NameValue(_) => false,
    }
}

pub fn of_predicate(meta: &Meta, env: Env) -> Cfg {
    match (eval(meta, env, false), eval(meta, env, true)) {
        (Truth::False, Truth::False) => Cfg::Dead,
        (Truth::False, _) => Cfg::Test,
        _ if names_test(meta, true) => Cfg::Test,
        _ => Cfg::Live,
    }
}

/// The combined effect of a node's own `#[cfg]`, `#[test]` and `#[bench]` attributes.
pub fn of_attrs(attrs: &[Attribute], env: Env) -> Cfg {
    let mut cfg = Cfg::Live;
    for attr in attrs {
        if attr.path().is_ident("cfg") {
            if let Ok(meta) = attr.parse_args::<Meta>() {
                cfg = cfg.and(of_predicate(&meta, env));
            }
        } else if attr.path().is_ident("test") || attr.path().is_ident("bench") {
            cfg = cfg.and(Cfg::Test);
        }
    }
    cfg
}
