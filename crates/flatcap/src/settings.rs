use serde::Deserialize;

/// The rule settings, as the `flatcap` field of the root package.json gives them.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub root_dir: Option<String>,
    pub packages_dir: Option<String>,
    pub scope: Option<String>,
    pub wrappers_dir: Option<String>,
    pub allow_source_directory: Option<bool>,
    pub crate_owner_prefix: Option<String>,
    pub crate_name_separator: Option<String>,
    pub rust_entry_path: Option<String>,
    pub allow_rust_src_subfolders: Vec<String>,
    pub component_roots: Option<Vec<String>>,
    pub component_folders: Option<Vec<String>>,
    pub allow_unpackaged_paths: Option<Vec<String>>,
    pub allow_dependency_cycles: Vec<String>,
    pub public_packages: Vec<String>,
    #[serde(rename = "crate")]
    pub shared_crate: Option<SharedCrate>,
}

/// The one crate that flatcap generates for every Rust package.
#[derive(Debug, Default, Clone, Deserialize)]
pub struct SharedCrate {
    pub name: String,
    /// Attributes of the whole crate, without the `#![…]`, such as `recursion_limit = "512"`.
    #[serde(default)]
    pub attributes: Vec<String>,
    #[serde(default)]
    pub split: Split,
    /// What runs the unit tests in place of Rust's harness, such as `rexc::testing::main()`: in each crate of a split with a package
    /// that lists the crate it starts with under `dev-dependencies`.
    #[serde(default, rename = "testMain")]
    pub test_main: Option<String>,
}

/// How many crates Cargo compiles the packages as (README, "Several crates").
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Split {
    #[default]
    None,
    /// One for each package.
    Packages,
    /// At most this many, with packages that belong together in one.
    Slices(usize),
}

/// The configuration: the `flatcap` field of the root package.json, or `--settings`.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    #[serde(flatten)]
    pub settings: Settings,
    /// Gitignore-style patterns of files to skip, like Oxlint's `ignorePatterns`.
    pub ignore_patterns: Vec<String>,
}
