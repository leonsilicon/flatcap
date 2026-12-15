use clap::{Parser, ValueEnum};
use flatcap_check::{check_files, paths, settings::Settings, CODE_EXTENSIONS};
use ignore::overrides::OverrideBuilder;
use ignore::WalkBuilder;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Text,
    Json,
}

/// Checks a Flatcap monorepo: package layout, names, manifests, imports, entrypoints and Rust packages.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Files or directories to check (default: the working directory).
    paths: Vec<PathBuf>,
    /// Settings as a JSON object, or `@path/to/settings.json` (the plugin's `settings.flatcap`).
    #[arg(long)]
    settings: Option<String>,
    /// Working directory that relative paths and `rootDir` resolve against.
    #[arg(long)]
    cwd: Option<PathBuf>,
    /// Gitignore-style pattern of files to skip (repeatable), like Oxlint's `ignorePatterns`.
    #[arg(long = "ignore-pattern")]
    ignore_patterns: Vec<String>,
    #[arg(long, value_enum, default_value = "text")]
    format: Format,
    /// Print the files that would be checked, one per line, and exit.
    #[arg(long)]
    list_files: bool,
}

fn load_settings(raw: Option<&str>) -> Result<Settings, String> {
    let Some(raw) = raw else {
        return Ok(Settings::default());
    };
    let text = match raw.strip_prefix('@') {
        Some(path) => {
            std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?
        }
        None => raw.to_string(),
    };
    serde_json::from_str(&text).map_err(|e| format!("invalid settings: {e}"))
}

fn main() -> ExitCode {
    let args = Args::parse();
    let settings = match load_settings(args.settings.as_deref()) {
        Ok(settings) => settings,
        Err(message) => {
            eprintln!("flatcap-check: {message}");
            return ExitCode::from(2);
        }
    };
    let cwd = match args
        .cwd
        .clone()
        .map(Ok)
        .unwrap_or_else(std::env::current_dir)
    {
        Ok(cwd) => paths::normalize(&cwd),
        Err(error) => {
            eprintln!("flatcap-check: {error}");
            return ExitCode::from(2);
        }
    };
    let roots: Vec<PathBuf> = if args.paths.is_empty() {
        vec![cwd.clone()]
    } else {
        args.paths
            .iter()
            .map(|p| paths::resolve(&cwd, &p.to_string_lossy()))
            .collect()
    };
    let mut overrides = OverrideBuilder::new(&cwd);
    for pattern in &args.ignore_patterns {
        // An override glob that starts with `!` excludes.
        if let Err(error) = overrides.add(&format!("!{pattern}")) {
            eprintln!("flatcap-check: bad --ignore-pattern {pattern}: {error}");
            return ExitCode::from(2);
        }
    }
    let overrides = match overrides.build() {
        Ok(overrides) => overrides,
        Err(error) => {
            eprintln!("flatcap-check: {error}");
            return ExitCode::from(2);
        }
    };
    let mut files: Vec<PathBuf> = Vec::new();
    for root in &roots {
        let mut walker = WalkBuilder::new(root);
        walker
            .overrides(overrides.clone())
            .hidden(false)
            .require_git(false)
            .parents(false)
            .git_global(false)
            .git_exclude(false);
        walker.filter_entry(|entry| {
            entry.file_name() != "node_modules" && entry.file_name() != ".git"
        });
        for entry in walker.build().filter_map(Result::ok) {
            if entry.file_type().is_some_and(|t| t.is_file()) {
                let path = entry.into_path();
                let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
                if CODE_EXTENSIONS.contains(&ext) {
                    files.push(paths::normalize(&path));
                }
            }
        }
    }
    files.sort();
    files.dedup();
    if args.list_files {
        for file in &files {
            println!("{}", file.display());
        }
        return ExitCode::SUCCESS;
    }
    let findings = check_files(settings, cwd.clone(), &files);
    match args.format {
        Format::Json => println!("{}", serde_json::to_string_pretty(&findings).unwrap()),
        Format::Text => {
            for f in &findings {
                println!(
                    "{}:{}:{}  {}  {}",
                    f.file, f.line, f.column, f.rule_id, f.message
                );
            }
            eprintln!(
                "flatcap-check: {} findings in {} files",
                findings.len(),
                files.len()
            );
        }
    }
    if findings.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
