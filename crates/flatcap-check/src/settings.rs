use serde::Deserialize;

/// The plugin's `settings.flatcap`.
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
    pub allow_rust_src_subfolders: Vec<String>,
    pub component_roots: Option<Vec<String>>,
    pub component_folders: Option<Vec<String>>,
    pub allow_unpackaged_paths: Option<Vec<String>>,
}
