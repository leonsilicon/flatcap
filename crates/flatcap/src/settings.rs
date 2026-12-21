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
    pub crates_dir: Option<String>,
    pub separate_crates: Vec<String>,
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
