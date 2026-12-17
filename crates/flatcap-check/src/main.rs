use clap::{Parser, ValueEnum};
use flatcap_check::{check_files, paths, resolve, settings::Settings, CODE_EXTENSIONS};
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
    /// Report only this rule (repeatable), by name with or without `flatcap/`. `rust-resolve` selects
    /// the Rust name-resolution rules, which need no JavaScript or TypeScript to be read.
    #[arg(long = "rule")]
    rules: Vec<String>,
    /// For the Rust rules, leave out code that only other platforms compile: a target triple such as
    /// aarch64-linux-android, or `host`.
    #[arg(long)]
    target: Option<String>,
    /// For the Rust rules, leave out test, bench and example targets and `#[cfg(test)]` code, which
    /// `cargo build` never compiles.
    #[arg(long)]
    no_tests: bool,
    /// Print the files that would be checked, one per line, and exit.
    #[arg(long)]
    list_files: bool,
}

/// Every rule of the JavaScript and TypeScript pass, as `rules.rs` names them.
const FILE_RULES: [&str; 16] = [
    "component-packages",
    "flat-package-files",
    "generated-files",
    "no-cross-package-reexports",
    "no-encapsulation-violating-imports",
    "no-export-from-private-file",
    "no-relative-imports",
    "no-undeclared-dependencies",
    "no-unpackaged-files",
    "no-unresolved-imports",
    "no-workspace-import-bypass",
    "package-manifest",
    "package-name",
    "package-name-matches-path",
    "private-script-files",
    "public-entrypoints",
];

/// The rules to report, or `None` for all of them.
fn selected_rules(args: &[String]) -> Result<Option<Vec<String>>, String> {
    if args.is_empty() {
        return Ok(None);
    }
    let mut selected = Vec::new();
    for arg in args {
        let name = arg.strip_prefix("flatcap/").unwrap_or(arg);
        if name == "rust-resolve" {
            selected.extend(resolve::RULES.iter().map(|r| r.to_string()));
        } else if FILE_RULES.contains(&name) || resolve::RULES.contains(&name) {
            selected.push(name.to_string());
        } else {
            return Err(format!("unknown rule {arg}"));
        }
    }
    Ok(Some(selected))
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
    let rules = match selected_rules(&args.rules) {
        Ok(rules) => rules,
        Err(message) => {
            eprintln!("flatcap-check: {message}");
            return ExitCode::from(2);
        }
    };
    let platform = match args.target.as_deref() {
        None => None,
        Some(target) => {
            let platform = if target == "host" {
                resolve::Platform::host()
            } else {
                resolve::Platform::of_triple(target)
            };
            if platform.is_none() {
                eprintln!("flatcap-check: unsupported --target {target}");
                return ExitCode::from(2);
            }
            platform
        }
    };
    let selects = |name: &str| rules.as_ref().is_none_or(|r| r.iter().any(|s| s == name));
    let file_rules = FILE_RULES.iter().any(|name| selects(name));
    let rust_rules = resolve::RULES.iter().any(|name| selects(name));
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
    for root in roots.iter().filter(|_| file_rules || args.list_files) {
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
    // The Rust rules read other files and share nothing with the file rules, so both run at once.
    let (mut findings, report) = std::thread::scope(|scope| {
        let rust = rust_rules.then(|| {
            let roots = &roots;
            scope.spawn(move || {
                resolve::check(
                    roots,
                    &resolve::Options {
                        platform,
                        tests: !args.no_tests,
                    },
                )
            })
        });
        let findings = check_files(settings, cwd.clone(), &files);
        let report = rust.map(|thread| {
            thread
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        });
        (findings, report)
    });
    let mut crates = 0;
    if let Some(report) = report {
        crates = report.crates;
        findings.extend(report.findings);
        findings.sort_by(|a, b| {
            (&a.file, a.start, &a.rule_id, &a.message)
                .cmp(&(&b.file, b.start, &b.rule_id, &b.message))
        });
    }
    if let Some(rules) = &rules {
        findings.retain(|f| {
            let name = f.rule_id.strip_prefix("flatcap/").unwrap_or(&f.rule_id);
            rules.iter().any(|r| r == name)
        });
    }
    match args.format {
        Format::Json => println!("{}", serde_json::to_string_pretty(&findings).unwrap()),
        Format::Text => {
            for f in &findings {
                println!(
                    "{}:{}:{}  {}  {}",
                    f.file, f.line, f.column, f.rule_id, f.message
                );
            }
            let mut checked = Vec::new();
            if file_rules {
                checked.push(format!("{} files", files.len()));
            }
            if crates > 0 {
                checked.push(format!("{crates} Rust crates"));
            }
            eprintln!(
                "flatcap-check: {} findings in {}",
                findings.len(),
                if checked.is_empty() {
                    "0 Rust crates".to_string()
                } else {
                    checked.join(" and ")
                }
            );
        }
    }
    if findings.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
