use clap::{Parser, Subcommand, ValueEnum};
use flatcap::{
    check, crates, fix, list_files, paths, resolve,
    settings::{Config, Settings, Split},
    Report, Request, Rules,
};
use ignore::overrides::OverrideBuilder;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod cargo_command;

/// Every thread allocates small strings and trees at once, which the system allocators serialize.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Text,
    Json,
}

/// Flatcap: the monorepo layout of reverse-DNS packages, checked natively.
#[derive(Parser)]
#[command(name = "flatcap", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check the workspace: package layout, names, manifests, imports, entrypoints and Rust packages.
    Check(Args),
    /// Write the Cargo.toml of the one crate that holds every Rust package, and the module wiring of each, from the
    /// `cargo` field of the packages' package.json. Needs `crate` in the configuration.
    Generate(GenerateArgs),
    /// Generate, then run a Cargo command for some packages: only they and what they need is compiled.
    Cargo(cargo_command::Args),
}

#[derive(clap::Args)]
struct GenerateArgs {
    /// Write nothing; exit with 1 if a generated file is missing or out of date.
    #[arg(long)]
    check: bool,
    /// Group the packages into slices again, and save that in flatcap.lock.
    #[arg(long)]
    regroup: bool,
    /// Configuration as a JSON object, or `@path/to/config.json`, in place of the `flatcap` field of the
    /// root package.json.
    #[arg(long)]
    settings: Option<String>,
    /// The workspace root (default: the working directory).
    #[arg(long)]
    cwd: Option<PathBuf>,
}

#[derive(clap::Args)]
struct Args {
    /// Files or directories to check (default: the working directory).
    paths: Vec<PathBuf>,
    /// Configuration as a JSON object, or `@path/to/config.json`, in place of the `flatcap` field of the
    /// root package.json.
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
    /// Parse every Rust file in full, also where a quick look finds nothing to report. The findings are
    /// the same; the tests hold flatcap to that.
    #[arg(long, hide = true)]
    parse_all: bool,
    /// Print the files that would be checked, one per line, and exit.
    #[arg(long)]
    list_files: bool,
    /// Make every edit that settles a finding without changing what the code does, then report what is left.
    #[arg(long, conflicts_with = "list_files")]
    fix: bool,
}

/// The configuration: `--settings` when given, else the `flatcap` field of `<cwd>/package.json`, else
/// the defaults.
fn load_config(raw: Option<&str>, cwd: &Path) -> Result<Config, String> {
    let Some(raw) = raw else {
        let manifest = cwd.join("package.json");
        let Ok(text) = std::fs::read_to_string(&manifest) else {
            return Ok(Config::default());
        };
        let value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| format!("{} does not parse: {e}", manifest.display()))?;
        return match value.get("flatcap") {
            None => Ok(Config::default()),
            Some(field) => serde_json::from_value(field.clone())
                .map_err(|e| format!("invalid \"flatcap\" in {}: {e}", manifest.display())),
        };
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
    let result = match Cli::parse().command {
        Command::Check(args) => run(&args),
        Command::Generate(args) => generate(&args),
        Command::Cargo(args) => cargo_command::run(&args),
    };
    match result {
        Ok(code) => code,
        Err(message) => {
            eprintln!("flatcap: {message}");
            ExitCode::from(2)
        }
    }
}

fn working_directory(given: Option<&Path>) -> Result<PathBuf, String> {
    let current = std::env::current_dir().map_err(|error| error.to_string())?;
    Ok(paths::normalize(&match given {
        Some(cwd) => current.join(cwd),
        None => current,
    }))
}

/// The parsers recurse as deep as the source nests, so give them more than a thread's default stack.
fn thread_pool() -> Result<rayon::ThreadPool, String> {
    rayon::ThreadPoolBuilder::new()
        .stack_size(64 << 20)
        .build()
        .map_err(|error| error.to_string())
}

/// What the packages ask for, or nothing after saying why it cannot be generated.
fn generated_plan(
    settings: &Settings,
    cwd: &Path,
    regroup: bool,
) -> Result<Option<crates::Plan>, String> {
    let plan = thread_pool()?
        .install(|| crates::plan_workspace(settings, cwd, regroup))
        .ok_or("set crate in the flatcap field of package.json, such as { \"name\": \"app\" }")?;
    if plan.problems.is_empty() {
        return Ok(Some(plan));
    }
    for problem in &plan.problems {
        let manifest = paths::relative(cwd, &problem.dir.join("package.json"));
        eprintln!("{manifest}: {}", problem.message);
    }
    eprintln!(
        "flatcap: {} problems; nothing was written",
        plan.problems.len()
    );
    Ok(None)
}

fn generate(args: &GenerateArgs) -> Result<ExitCode, String> {
    let cwd = working_directory(args.cwd.as_deref())?;
    let settings = load_config(args.settings.as_deref(), &cwd)?.settings;
    let Some(plan) = generated_plan(&settings, &cwd, args.regroup)? else {
        return Ok(ExitCode::from(1));
    };
    let shown = |path: &Path| paths::relative(&cwd, path);
    if args.check {
        let stale = plan.stale();
        print(|out| {
            stale
                .iter()
                .try_for_each(|path| writeln!(out, "{}", shown(path)))
        });
        eprintln!(
            "flatcap: {} of {} generated files are missing or out of date",
            stale.len(),
            plan.files.len()
        );
        return Ok(ExitCode::from(u8::from(!stale.is_empty())));
    }
    let changed = plan
        .write()
        .map_err(|error| format!("cannot write the generated files: {error}"))?;
    let parts = match plan.parts.len() {
        0 => String::new(),
        count => format!(", as {count} crates"),
    };
    eprintln!(
        "flatcap: {} packages in the crate {}{parts}; {changed} files changed",
        plan.packages.len(),
        plan.crate_name
    );
    if settings
        .shared_crate
        .is_some_and(|c| c.split == Split::Packages)
    {
        for part in plan.parts.iter().filter(|part| part.packages.len() > 1) {
            let names = part.packages.iter().map(|at| plan.packages[*at].name());
            let names: Vec<&str> = names.collect();
            eprintln!(
                "flatcap: these use each other, so they are one crate: {}",
                names.join(", ")
            );
        }
    }
    if plan.ungrouped > 0 {
        let packages = match plan.ungrouped {
            1 => "1 package is".to_string(),
            count => format!("{count} packages are"),
        };
        eprintln!(
            "flatcap: {packages} newer than the groups in flatcap.lock, which --regroup makes again"
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn request(args: &Args) -> Result<Request, String> {
    let platform = match args.target.as_deref() {
        None => None,
        Some(target) => Some(
            if target == "host" {
                resolve::Platform::host()
            } else {
                resolve::Platform::of_triple(target)
            }
            .ok_or_else(|| format!("unsupported --target {target}"))?,
        ),
    };
    let rules = Rules::select(&args.rules)?;
    let cwd = working_directory(args.cwd.as_deref())?;
    let Config {
        settings,
        ignore_patterns,
    } = load_config(args.settings.as_deref(), &cwd)?;
    let mut excluded = OverrideBuilder::new(&cwd);
    for pattern in ignore_patterns.iter().chain(&args.ignore_patterns) {
        // An override glob that starts with `!` excludes.
        excluded
            .add(&format!("!{pattern}"))
            .map_err(|error| format!("bad ignore pattern {pattern}: {error}"))?;
    }
    let mut paths: Vec<PathBuf> = if args.paths.is_empty() {
        vec![cwd.clone()]
    } else {
        args.paths
            .iter()
            .map(|path| paths::normalize(&cwd.join(path)))
            .collect()
    };
    // A Git hook may pass files that the commit deletes.
    paths.retain(|path| {
        let exists = path.exists();
        if !exists {
            eprintln!("flatcap: skipped {} (does not exist)", path.display());
        }
        exists
    });
    Ok(Request {
        settings,
        cwd,
        paths,
        excluded: excluded.build().map_err(|error| error.to_string())?,
        rules,
        rust: resolve::Options {
            platform,
            tests: !args.no_tests,
            parse_all: args.parse_all,
        },
    })
}

fn run(args: &Args) -> Result<ExitCode, String> {
    let request = request(args)?;
    let pool = thread_pool()?;
    if args.list_files {
        let files = pool.install(|| list_files(&request));
        print(|out| {
            files
                .iter()
                .try_for_each(|file| writeln!(out, "{}", file.display()))
        });
        return Ok(ExitCode::SUCCESS);
    }
    let report = pool.install(|| match args.fix {
        true => check_and_fix(&request),
        false => check(&request),
    });
    for (file, reason) in &report.skipped {
        eprintln!("flatcap: skipped {} ({reason})", file.display());
    }
    match args.format {
        Format::Json => print(|out| {
            serde_json::to_writer_pretty(&mut *out, &report.findings)?;
            writeln!(out)
        }),
        Format::Text => {
            print(|out| write_text(out, &report, &request.cwd));
            eprintln!("flatcap: {}", summary(&report));
        }
    }
    // Everything is printed; the operating system frees memory faster than destructors do.
    std::process::exit(if report.findings.is_empty() { 0 } else { 1 });
}

/// Checks and edits until there is nothing left to edit, and returns the last report.
fn check_and_fix(request: &Request) -> Report {
    let (mut edits, mut files) = (0, 0);
    let mut report = check(request);
    // An edit inside another waits for the next round.
    for _ in 0..10 {
        let applied = fix::apply(&report.findings);
        for (file, reason) in &applied.failed {
            eprintln!("flatcap: left {} as it was: {reason}", file.display());
        }
        if applied.edits == 0 {
            break;
        }
        edits += applied.edits;
        files = files.max(applied.files);
        report = check(request);
    }
    eprintln!("flatcap: made {edits} edits in {files} files");
    report
}

/// Writes to standard output. A reader that stops early, such as `head`, is not an error.
fn print(write: impl FnOnce(&mut dyn Write) -> std::io::Result<()>) {
    let mut out = BufWriter::with_capacity(64 << 10, std::io::stdout().lock());
    let written = write(&mut out).and_then(|()| out.flush());
    if let Err(error) = written {
        if error.kind() != std::io::ErrorKind::BrokenPipe {
            eprintln!("flatcap: cannot write the findings: {error}");
            std::process::exit(2);
        }
    }
}

fn write_text(out: &mut dyn Write, report: &Report, cwd: &Path) -> std::io::Result<()> {
    for f in &report.findings {
        // Paths relative to the working directory; a message that opens with its own file's path
        // (a manifest finding) drops it.
        let path = Path::new(&f.file);
        let file = path.strip_prefix(cwd).unwrap_or(path).display().to_string();
        let message = f
            .message
            .strip_prefix(&file)
            .and_then(|rest| rest.strip_prefix(": "))
            .unwrap_or(&f.message);
        writeln!(
            out,
            "{file}:{}:{}  {}  {message}",
            f.line, f.column, f.rule_id
        )?;
    }
    Ok(())
}

fn summary(report: &Report) -> String {
    let files = report.files.map(|files| format!("{files} files"));
    let crates =
        (report.crates > 0 || files.is_none()).then(|| format!("{} Rust crates", report.crates));
    let checked: Vec<String> = files.into_iter().chain(crates).collect();
    let fixable = report.findings.iter().filter(|f| f.fix.is_some()).count();
    let fixable = match fixable {
        0 => String::new(),
        _ => format!("; --fix settles {fixable} of them"),
    };
    format!(
        "{} findings in {}{fixable}",
        report.findings.len(),
        checked.join(" and ")
    )
}
