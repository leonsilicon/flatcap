//! `flatcap cargo`: runs Cargo for some packages, so that only they and what they need is compiled.

use crate::{generated_plan, load_config};
use flatcap::condition::{read_platform, Platform};
use flatcap::crates::{Plan, TestPlace, ALL_LIBRARIES, SHARED_TESTS};
use flatcap::paths::{file_name, inside, normalize, relative};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

#[derive(clap::Args)]
pub struct Args {
    /// The Cargo command: check, clippy, test, build, run, bench, doc and so on.
    command: String,
    /// Packages, by a path in one, a package name, or the end of its path when only one ends that way
    /// (default: the package of the working directory).
    packages: Vec<String>,
    /// The packages with files that differ from a commit (default: the last one), and those Git does not track.
    #[arg(long, value_name = "COMMIT", num_args = 0..=1, require_equals = true, default_missing_value = "HEAD")]
    changed: Option<String>,
    /// Every package.
    #[arg(long, conflicts_with_all = ["packages", "changed"])]
    all: bool,
    /// Configuration as a JSON object, or `@path/to/config.json`, in place of the `flatcap` field of the
    /// root package.json.
    #[arg(long)]
    settings: Option<String>,
    /// The workspace root (default: the nearest folder around the working directory that configures flatcap).
    #[arg(long)]
    cwd: Option<PathBuf>,
    /// Arguments for Cargo, after `--`.
    #[arg(last = true)]
    args: Vec<String>,
}

/// The nearest folder at or above `dir` whose package.json has a `flatcap` field.
fn find_root(dir: &Path) -> Option<PathBuf> {
    let configured = |dir: &&Path| {
        let text = std::fs::read_to_string(dir.join("package.json")).unwrap_or_default();
        let manifest: Option<serde_json::Value> = serde_json::from_str(&text).ok();
        manifest.is_some_and(|manifest| manifest.get("flatcap").is_some())
    };
    dir.ancestors().find(configured).map(Path::to_path_buf)
}

pub fn run(args: &Args) -> Result<ExitCode, String> {
    let here = normalize(&std::env::current_dir().map_err(|error| error.to_string())?);
    let root = match &args.cwd {
        Some(cwd) => normalize(&here.join(cwd)),
        None => find_root(&here).ok_or("no package.json here or above has a flatcap field")?,
    };
    let settings = load_config(args.settings.as_deref(), &root)?.settings;
    let Some(plan) = generated_plan(&settings, &root, false)? else {
        return Ok(ExitCode::from(1));
    };
    plan.write()
        .map_err(|error| format!("cannot write the generated files: {error}"))?;

    let tests = compiles_tests(&args.command, &args.args);
    let cargo = |parts: &BTreeSet<&str>, args_of_view: &[String], rest: &[String]| {
        let mut cargo = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
        // Relative paths in the arguments, and in those of a program that Cargo runs, are the caller's.
        if !inside(&root, &here) {
            cargo.current_dir(&root);
        }
        cargo.arg(&args.command);
        cargo.arg("--manifest-path").arg(root.join("Cargo.toml"));
        cargo.args(["--package", &plan.crate_name]);
        cargo.args(parts.iter().flat_map(|name| ["--package", name]));
        cargo.args(args_of_view).args(rest);
        start(cargo)
    };
    if args.all {
        let every = plan.parts.iter().map(|part| part.name.as_str());
        let every = every.filter(|_| compiles_each(&args.command));
        return cargo(&every.collect(), &[], &args.args);
    }

    let chosen = match &args.changed {
        Some(commit) => {
            let mut chosen = changed(&plan, &root, commit)?;
            chosen.extend(named(&plan, &here, &args.packages)?);
            chosen
        }
        None if args.packages.is_empty() => {
            let package = package_around(&plan, &here)
                .ok_or("this folder is in no Rust package: name one, or use --changed or --all")?;
            BTreeSet::from([package])
        }
        None => named(&plan, &here, &args.packages)?,
    };
    if chosen.is_empty() {
        eprintln!("flatcap: no Rust package has changed");
        return Ok(ExitCode::SUCCESS);
    }
    let chosen: Vec<usize> = chosen.into_iter().collect();
    let target = target(&args.args);
    let platform = platform(&root, target.as_deref())?;
    // Cargo turns on what a package lists, but not what only its tests use or what depends on the platform.
    let asked = features(&args.args);
    let (mut features, needed) = plan.view(&chosen, &asked, &platform, tests);
    let names: Vec<&str> = chosen.iter().map(|at| plan.packages[*at].name()).collect();
    let shown = match names.as_slice() {
        [one] => (*one).to_string(),
        many => format!("{} packages", many.len()),
    };
    if !is_quiet(&args.args) {
        eprintln!(
            "flatcap: cargo {} for {shown}, with {} that {} needs",
            args.command,
            plural(needed.len().saturating_sub(chosen.len()), "package"),
            if names.len() == 1 {
                "it"
            } else {
                "one of them"
            },
        );
    }
    // With every library on, Cargo joins their features as for the whole crate, and compiles none of them again.
    // Some of them exist only for this computer's platform.
    if target.is_none() {
        features.insert(ALL_LIBRARIES.to_string());
    }
    let list = features.iter().cloned().collect::<Vec<_>>().join(",");
    let view = [
        "--no-default-features".to_string(),
        "--features".to_string(),
        list,
    ];
    let parts = chosen.iter().filter_map(|at| *plan.part_of.get(*at)?);
    let parts = parts.filter(|_| compiles_each(&args.command));
    let parts: BTreeSet<&str> = parts.map(|part| plan.parts[part].name.as_str()).collect();
    let mut result = ExitCode::SUCCESS;
    for run in runs(&plan, &chosen, args, &features, &platform) {
        let code = cargo(&parts, &view, &run)?;
        if code != ExitCode::SUCCESS {
            if !args.args.iter().any(|arg| arg == "--no-fail-fast") {
                return Ok(code);
            }
            result = code;
        }
    }
    Ok(result)
}

/// Whether a Cargo command is about the code of the crates it is given, and not only about what they are for others.
/// The rest get the crate itself, which has all programs, and compiles what it needs.
fn compiles_each(command: &str) -> bool {
    matches!(
        command,
        "check" | "c" | "clippy" | "test" | "t" | "bench" | "fix"
    )
}

fn plural(count: usize, noun: &str) -> String {
    match count {
        1 => format!("1 {noun}"),
        _ => format!("{count} {noun}s"),
    }
}

fn start(mut cargo: Command) -> Result<ExitCode, String> {
    let status = cargo
        .status()
        .map_err(|error| format!("cannot start {}: {error}", cargo.get_program().display()))?;
    Ok(match status.code() {
        Some(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        None => ExitCode::from(1),
    })
}

/// The value of each `--name value` or `--name=value` that Cargo gets.
fn values<'a>(args: &'a [String], names: &'a [&str]) -> impl Iterator<Item = &'a str> {
    let end = args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(args.len());
    args[..end].iter().enumerate().filter_map(move |(at, arg)| {
        if names.contains(&arg.as_str()) {
            return args[..end].get(at + 1).map(String::as_str);
        }
        let (name, value) = arg.split_once('=')?;
        names.contains(&name).then_some(value)
    })
}

fn is_quiet(args: &[String]) -> bool {
    let mut options = args.iter().take_while(|arg| *arg != "--");
    options.any(|arg| arg == "--quiet" || arg == "-q")
}

fn features(args: &[String]) -> Vec<String> {
    let lists = values(args, &["--features", "-F"]);
    let names = lists.flat_map(|list| list.split([',', ' ']));
    names
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The target that Cargo is told to compile for, if any.
fn target(args: &[String]) -> Option<String> {
    let given = values(args, &["--target"]).next().map(str::to_owned);
    given.or_else(|| std::env::var("CARGO_BUILD_TARGET").ok())
}

/// What rustc says about a target, or about this computer.
fn platform(root: &Path, target: Option<&str>) -> Result<Platform, String> {
    let mut rustc = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
    rustc.current_dir(root).args(["--print", "cfg"]);
    rustc.args(target.map(|target| format!("--target={target}")));
    let output = rustc
        .output()
        .map_err(|error| format!("cannot start rustc: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    Ok(read_platform(&String::from_utf8_lossy(&output.stdout)))
}

/// Whether Cargo compiles tests, and so what only they use.
fn compiles_tests(command: &str, args: &[String]) -> bool {
    let options = args.iter().take_while(|arg| *arg != "--");
    matches!(command, "test" | "t" | "bench")
        || options.into_iter().any(|arg| {
            matches!(
                arg.as_str(),
                "--tests" | "--all-targets" | "--benches" | "--bench" | "--test"
            ) || arg.starts_with("--test=")
                || arg.starts_with("--bench=")
                || arg == "--profile=test"
        })
}

/// Options of `cargo test` whose value is the next argument.
const CARGO_VALUES: &[&str] = &[
    "--package",
    "-p",
    "--exclude",
    "--features",
    "-F",
    "--bin",
    "--example",
    "--test",
    "--bench",
    "--target",
    "--profile",
    "--jobs",
    "-j",
    "--manifest-path",
    "--target-dir",
    "--lockfile-path",
    "--message-format",
    "--color",
    "--config",
    "-Z",
];
/// The same for the program that runs the tests.
const TEST_VALUES: &[&str] = &[
    "--test-threads",
    "--skip",
    "--format",
    "--color",
    "--logfile",
    "--shuffle-seed",
    "-Z",
];

/// Whether an argument is no option and no option's value, so that it names a test.
fn names_a_test(args: &[String], with_value: &[&str]) -> bool {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if with_value.contains(&arg.as_str()) {
            args.next();
        } else if !arg.starts_with('-') {
            return true;
        }
    }
    false
}

/// Options of Cargo that select programs by their kind.
const SELECT_KIND: &[&str] = &[
    "--lib",
    "--bins",
    "--examples",
    "--tests",
    "--benches",
    "--all-targets",
    "--doc",
];
/// Those that select a program that only one package can have, by its name.
const SELECT_ONE: &[&str] = &["--bin", "--example", "--bench"];

/// What the caller gave Cargo, with each test found in the program that it is in.
#[derive(Default)]
struct Asked {
    /// What the names of the tests start with that were chosen from the program that packages share.
    shared: Vec<String>,
    /// The options that select packages' own programs.
    own: Vec<String>,
    /// The other options that select programs.
    kinds: Vec<String>,
    rest: Vec<String>,
}

fn asked(plan: &Plan, chosen: &[usize], args: &[String]) -> Asked {
    let mut asked = Asked::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (option, value) = match arg.split_once('=') {
            Some((option, value)) => (option, Some(value.to_string())),
            None => (arg.as_str(), None),
        };
        if SELECT_KIND.contains(&option) {
            asked.kinds.push(arg.clone());
        } else if option != "--test" && !SELECT_ONE.contains(&option) {
            asked.rest.push(arg.clone());
        } else if let Some(name) = value.or_else(|| args.next().cloned()) {
            let places = chosen.iter().filter(|_| option == "--test");
            let places: Vec<TestPlace> = places
                .filter_map(|at| plan.test_named(*at, &name))
                .collect();
            if places.is_empty() {
                let list = match option == "--test" {
                    true => &mut asked.kinds,
                    false => &mut asked.own,
                };
                list.extend([option.to_string(), name]);
            }
            for place in places {
                match place {
                    TestPlace::Shared(tests) => asked.shared.push(tests),
                    TestPlace::Own(program) => asked.own.extend([option.to_string(), program]),
                }
            }
        } else {
            // Cargo says which names there are.
            asked.kinds.push(arg.clone());
        }
    }
    asked
}

/// The arguments of each Cargo command to run. Tests can take two: of the programs that packages share, only the tests
/// with certain names run, and these do not start so in a program that a package has of its own.
fn runs(
    plan: &Plan,
    chosen: &[usize],
    args: &Args,
    features: &BTreeSet<String>,
    platform: &Platform,
) -> Vec<Vec<String>> {
    let split = args.args.iter().position(|arg| arg == "--");
    let (cargo, after) = args.args.split_at(split.unwrap_or(args.args.len()));
    let Asked {
        shared,
        mut own,
        mut kinds,
        rest,
    } = asked(plan, chosen, cargo);
    let mut filters = shared;
    let everything = filters.is_empty() && own.is_empty();
    let modules = everything || !kinds.is_empty();
    let has = |kind: &str| kinds.iter().any(|arg| arg == kind);
    let programs = match everything {
        true if kinds.is_empty() || has("--tests") || has("--all-targets") => {
            &["--bin", "--test"][..]
        }
        true if has("--bins") => &["--bin"],
        _ => &[],
    };
    if !filters.is_empty() {
        kinds.extend(["--test".to_string(), SHARED_TESTS.to_string()]);
    }

    let tests = matches!(args.command.as_str(), "test" | "t");
    let named = names_a_test(cargo, CARGO_VALUES)
        || names_a_test(after.get(1..).unwrap_or_default(), TEST_VALUES);
    if !tests || named {
        return vec![[&rest, &kinds, &own, after].concat()];
    }

    let mut runs = Vec::new();
    if modules || !filters.is_empty() {
        if modules {
            let modules = chosen.iter().map(|at| &plan.packages[*at].module);
            filters.extend(modules.map(|module| format!("{module}::")));
        }
        let start: &[String] = match split {
            Some(_) => &[],
            None => &["--".to_string()],
        };
        runs.push([&rest, &kinds, after, start, &filters].concat());
    }
    for at in chosen {
        let found = plan.test_programs(*at, features, platform).into_iter();
        own.extend(
            found
                .filter(|[kind, _]| programs.contains(&&**kind))
                .flatten(),
        );
    }
    if !own.is_empty() {
        runs.push([&rest, &own, after].concat());
    }
    runs
}

/// The innermost Rust package that a path is in.
fn package_around(plan: &Plan, path: &Path) -> Option<usize> {
    let around = plan.packages.iter().enumerate();
    around
        .filter(|(_, package)| inside(&package.info.dir, path))
        .max_by_key(|(_, package)| package.info.dir.as_os_str().len())
        .map(|(index, _)| index)
}

fn named(plan: &Plan, here: &Path, names: &[String]) -> Result<BTreeSet<usize>, String> {
    let mut out = BTreeSet::new();
    for name in names {
        out.extend(package_named(plan, here, name)?);
    }
    Ok(out)
}

fn package_named(plan: &Plan, here: &Path, name: &str) -> Result<Vec<usize>, String> {
    let packages = || plan.packages.iter().enumerate();
    let exact = packages().find(|(_, package)| {
        package.name() == name || package.lib_name == name || package.module == name
    });
    if let Some((index, _)) = exact {
        return Ok(vec![index]);
    }
    let path = normalize(&here.join(name));
    if path.exists() {
        if let Some(index) = package_around(plan, &path) {
            return Ok(vec![index]);
        }
        let below: Vec<usize> = packages()
            .filter(|(_, package)| inside(&path, &package.info.dir))
            .map(|(index, _)| index)
            .collect();
        if !below.is_empty() {
            return Ok(below);
        }
    }
    // The end of its path, with the dots of a package name or with slashes.
    let dotted = |path: &str| format!(".{}", path.trim_matches('/').replace('/', "."));
    let end = dotted(name);
    let location = |index: usize| relative(&plan.folder, &plan.packages[index].info.dir);
    let matches: Vec<usize> = packages()
        .filter(|(index, _)| dotted(&location(*index)).ends_with(&end))
        .map(|(index, _)| index)
        .collect();
    match matches.as_slice() {
        [_] => Ok(matches),
        [] => Err(format!("no Rust package is called {name}")),
        many => {
            let list: Vec<String> = many.iter().map(|index| location(*index)).collect();
            Err(format!(
                "{} packages end in {name}: {}",
                many.len(),
                list.join(", ")
            ))
        }
    }
}

/// The packages with files that Git says differ from `commit`.
fn changed(plan: &Plan, root: &Path, commit: &str) -> Result<BTreeSet<usize>, String> {
    let git = |args: &[&str]| -> Result<Vec<PathBuf>, String> {
        let output = Command::new("git")
            .args(args)
            .current_dir(root)
            .output()
            .map_err(|error| format!("cannot start git: {error}"))?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
        }
        let names = output.stdout.split(|byte| *byte == 0);
        Ok(names
            .filter(|name| !name.is_empty())
            .map(|name| root.join(path_of(name)))
            .collect())
    };
    let mut files = git(&["diff", "--name-only", "--relative", "-z", commit, "--"])?;
    files.extend(git(&["ls-files", "--others", "--exclude-standard", "-z"])?);
    let mut packages = BTreeSet::new();
    let mut outside = 0;
    for file in &files {
        // flatcap writes these, from what else has changed.
        if file_name(file).starts_with('-') && file.extension().is_some_and(|e| e == "rs") {
            continue;
        }
        match package_around(plan, file) {
            Some(index) => {
                packages.insert(index);
            }
            None => {
                let counts =
                    file.extension().is_some_and(|e| e == "rs") || file_name(file) == "Cargo.toml";
                outside += usize::from(counts && !inside(&plan.folder, file));
            }
        }
    }
    if outside > 0 {
        eprintln!(
            "flatcap: {} outside {} changed too, which this does not cover",
            plural(outside, "Rust file"),
            relative(root, &plan.folder)
        );
    }
    Ok(packages)
}

#[cfg(unix)]
fn path_of(name: &[u8]) -> OsString {
    std::os::unix::ffi::OsStringExt::from_vec(name.to_vec())
}

#[cfg(not(unix))]
fn path_of(name: &[u8]) -> OsString {
    String::from_utf8_lossy(name).into_owned().into()
}
