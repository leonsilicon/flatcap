//! Stands between Cargo and the compiler: compiles a crate that can be cut as several, and passes on everything else.

use crate::root::{Root, EARLIER};
use cargo_knife::{cut, Module};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

/// The variables in which `cargo knife` tells its settings to this. The first is always there.
pub const SLICES: &str = "CARGO_KNIFE_SLICES";
pub const WRAPPER: &str = "CARGO_KNIFE_WRAPPER";
pub const REPORT: &str = "CARGO_KNIFE_REPORT";

/// How many bytes of source go into a slice when the user gives no number. The compiler took 4.4 GB for a slice of 2.7
/// MB, and 12 to 15 GB for a crate of 21 MB.
const SLICE_SIZE: u64 = 3_000_000;

pub fn run(args: &[OsString]) -> Result<ExitCode, String> {
    match Unit::read(args)? {
        Some(unit) => unit.compile(args),
        None => pass_on(args),
    }
}

/// Runs the compiler as Cargo wanted it to, through the wrapper that would be in this one's place.
fn pass_on(args: &[OsString]) -> Result<ExitCode, String> {
    let wrapper = std::env::var_os(WRAPPER).filter(|wrapper| !wrapper.is_empty());
    let mut words = wrapper.iter().chain(args);
    let program = words
        .next()
        .ok_or("cargo-knife got no compiler to start; run it as `cargo knife`")?;
    let mut command = Command::new(program);
    command.args(words);
    let error = |error| format!("cannot start {}: {error}", program.display());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(error(command.exec()))
    }
    #[cfg(not(unix))]
    {
        let status = command.status().map_err(error)?;
        Ok(ExitCode::from(status.code().map_or(1, |code| code as u8)))
    }
}

/// A crate that Cargo wants to have compiled, and that can be cut.
struct Unit {
    /// The compiler, after the program that runs it if there is one, such as clippy's.
    compiler: Vec<String>,
    args: Vec<String>,
    /// Whether there are so many arguments that Cargo gave them in a file.
    in_file: bool,
    /// Which argument is the root file.
    root: usize,
    /// Which modules of the root file each names.
    uses: BTreeMap<String, Vec<String>>,
}

impl Unit {
    /// Reads the arguments from Cargo. It is no such unit if the manifest does not say what the modules of its root
    /// file use.
    fn read(given: &[OsString]) -> Result<Option<Unit>, String> {
        let Some(folder) = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from) else {
            return Ok(None);
        };
        let manifest = std::fs::read_to_string(folder.join("Cargo.toml")).unwrap_or_default();
        if !manifest.contains("metadata.knife") {
            return Ok(None);
        }
        let Some(words) = given
            .iter()
            .map(|arg| arg.to_str())
            .collect::<Option<Vec<_>>>()
        else {
            return Ok(None);
        };
        let start = words.iter().position(|arg| arg.starts_with(['-', '@']));
        let (compiler, rest) = words.split_at(start.unwrap_or(words.len()));
        let mut args = Vec::new();
        let mut in_file = false;
        for arg in rest {
            let Some(file) = arg.strip_prefix('@') else {
                args.push(arg.to_string());
                continue;
            };
            let text = std::fs::read_to_string(file);
            let text = text.map_err(|error| format!("cannot read {file}: {error}"))?;
            args.extend(text.lines().map(str::to_owned));
            in_file = true;
        }
        let manifest: toml::Table = manifest
            .parse()
            .map_err(|error| format!("{}/Cargo.toml: {error}", folder.display()))?;
        let roots = manifest
            .get("package")
            .and_then(|package| package.get("metadata")?.get("knife")?.as_table());
        for (file, uses) in roots.into_iter().flatten() {
            let Ok(file) = std::fs::canonicalize(folder.join(file)) else {
                continue;
            };
            let same = |arg: &String| {
                arg.ends_with(".rs") && std::fs::canonicalize(arg).is_ok_and(|arg| arg == file)
            };
            let Some(root) = args.iter().position(same) else {
                continue;
            };
            let uses = uses.clone().try_into().map_err(|error| {
                format!("package.metadata.knife has to list what each module uses: {error}")
            })?;
            return Ok(Some(Unit {
                compiler: compiler.iter().map(|word| word.to_string()).collect(),
                args,
                in_file,
                root,
                uses,
            }));
        }
        Ok(None)
    }

    fn has(&self, arg: &str) -> bool {
        self.args.iter().any(|a| a == arg)
    }

    fn value(&self, option: &str) -> Option<&str> {
        let mut args = self.args.iter();
        args.find(|arg| *arg == option)?;
        args.next().map(String::as_str)
    }

    /// The value of a `-C` option.
    fn setting(&self, key: &str) -> Option<&str> {
        let mut values = self.args.iter().map(|arg| arg.trim_start_matches("-C"));
        values.find_map(|value| value.strip_prefix(key)?.strip_prefix('='))
    }

    fn compile(&self, given: &[OsString]) -> Result<ExitCode, String> {
        let file = Path::new(&self.args[self.root]);
        let root = Root::read(file)?;
        // One compiler at a time: Cargo can want the library and its tests at the same time. Where files have no locks,
        // it only takes more memory.
        let _lock = File::open(file).and_then(|file| file.lock().map(|()| file));
        let modules = self.modules(&root)?;
        let parts = cut(&modules, slices(&modules));
        if parts.len() < 2 {
            return pass_on(given);
        }

        let name = self.value("--crate-name").unwrap_or("crate");
        let folder = PathBuf::from(
            self.value("--out-dir")
                .ok_or("the compiler got no --out-dir")?,
        );
        // The crates that use this one get this folder from Cargo, because its build script names it.
        let hidden = std::env::var_os("OUT_DIR").map(PathBuf::from);
        let hidden = hidden.filter(|hidden| self.has(&format!("dependency={}", hidden.display())));
        let hidden = hidden.ok_or_else(|| {
            format!("the build script of {name} has to print \"cargo::rustc-link-search=dependency=\" and its OUT_DIR, where the slices go")
        })?;
        let tests = self.has("--test");
        let links = self.emits("link");
        let last = parts.len() - 1;
        // Whether a later part uses a slice, or one that this passes on. The crate itself passes on all.
        let is_needed = |at: usize| {
            let before: HashSet<usize> = parts[..=at].iter().flatten().copied().collect();
            let mut later = parts[at + 1..].iter().flatten();
            at < last
                && (!tests || later.any(|m| modules[*m].uses.iter().any(|u| before.contains(u))))
        };
        let extra = self.setting("extra-filename").unwrap_or_default();
        let file_of = |folder: &Path, suffix: &str, kind: &str| {
            folder.join(format!("{name}{extra}{suffix}.{kind}"))
        };
        let mut done = Done::default();
        let mut earlier: Vec<String> = Vec::new();
        for (at, part) in parts.iter().enumerate() {
            let text = root.slice(part, file.parent().unwrap_or(file), !earlier.is_empty());
            let suffix = format!("-{}", at + 1);
            let slice = format!("slice {} of {} of {name}", at + 1, parts.len());
            // The part of the crate that Cargo knows, or a program with some of its tests.
            if tests || at == last {
                let is_own = at == last && !(tests && links);
                let own = if is_own { "" } else { &suffix };
                let mut args = self.args_with(own, own);
                args.extend(earlier.iter().cloned());
                if !self.start(&args, &text, is_own, &slice, &mut done)? {
                    return Ok(ExitCode::from(1));
                }
                done.read(&file_of(&folder, own, "d"), is_own)?;
            }
            // The library for the slices after it, with what is there only for tests.
            if is_needed(at) {
                let mut args = self.library(&hidden, &suffix, tests);
                args.extend(earlier.iter().cloned());
                if !self.start(&args, &text, false, &slice, &mut done)? {
                    return Ok(ExitCode::from(1));
                }
                done.read(&file_of(&hidden, &suffix, "d"), false)?;
                let kind = if links { "rlib" } else { "rmeta" };
                let library = file_of(&hidden, &suffix, kind);
                let library = library.with_file_name(format!(
                    "lib{}",
                    library.file_name().unwrap_or_default().display()
                ));
                earlier = vec![
                    "--extern".to_string(),
                    format!("{EARLIER}={}", library.display()),
                ];
                earlier.extend(self.folders_of_dependencies());
            } else {
                earlier.clear();
            }
        }
        if tests && links {
            let mut args = self.args_with("", "");
            args.retain(|arg| arg != "--test");
            args.extend(["--crate-type", "bin"].map(str::to_owned));
            let text = ALL_TESTS.replace("PARTS", &parts.len().to_string());
            if !self.start(
                &args,
                &text,
                true,
                &format!("the tests of {name}"),
                &mut done,
            )? {
                return Ok(ExitCode::from(1));
            }
            done.read(&file_of(&folder, "", "d"), true)?;
        }
        done.write(&file_of(&folder, "", "d"), file)?;
        let kind = if tests { " (tests)" } else { "" };
        report(&format!("{name}{kind} in {} slices", parts.len()));
        Ok(ExitCode::SUCCESS)
    }

    /// Options that let the compiler find what the earlier slices use. Cargo gives it the dependencies of this crate by
    /// their files, which it takes only for what the code itself names.
    fn folders_of_dependencies(&self) -> impl Iterator<Item = String> {
        let pairs = self.args.windows(2).filter(|pair| pair[0] == "--extern");
        let files = pairs.filter_map(|pair| Some(Path::new(pair[1].split_once('=')?.1)));
        let folders: BTreeSet<&Path> = files.filter_map(Path::parent).collect();
        let options = folders.into_iter().map(|folder| {
            let folder = format!("dependency={}", folder.display());
            ["-L".to_string(), folder]
        });
        options.flatten().collect::<Vec<_>>().into_iter()
    }

    fn emits(&self, kind: &str) -> bool {
        let mut lists = self
            .args
            .iter()
            .filter_map(|arg| arg.strip_prefix("--emit="));
        lists.any(|list| list.split(',').any(|item| item == kind))
    }

    fn modules(&self, root: &Root) -> Result<Vec<Module>, String> {
        let enabled = self.args.iter().filter_map(|arg| {
            let value = arg.strip_prefix("feature=\"")?;
            value.strip_suffix('"')
        });
        let sizes = root.sizes(&enabled.collect(), self.has("--test"));
        let index = root.modules.iter().enumerate();
        let index: BTreeMap<&str, usize> = index.map(|(at, m)| (m.name.as_str(), at)).collect();
        let modules = root.modules.iter().zip(sizes).map(|(module, size)| {
            let uses = self.uses.get(&module.name).into_iter().flatten();
            let uses = uses.map(|used| {
                index.get(used.as_str()).copied().ok_or_else(|| {
                    format!(
                        "package.metadata.knife says that {} uses {used}, which is no module of {}",
                        module.name, self.args[self.root]
                    )
                })
            });
            Ok(Module {
                size,
                uses: uses.collect::<Result<_, String>>()?,
            })
        });
        modules.collect()
    }

    /// The arguments with the root file from standard input and other names for what the compiler writes.
    fn args_with(&self, file_suffix: &str, id_suffix: &str) -> Vec<String> {
        let mut args = self.args.clone();
        args[self.root] = "-".to_string();
        for (key, suffix) in [("extra-filename", file_suffix), ("metadata", id_suffix)] {
            let setting = args.iter_mut().find(|arg| {
                let value = arg.trim_start_matches("-C").strip_prefix(key);
                value.is_some_and(|value| value.starts_with('='))
            });
            match setting {
                Some(setting) => setting.push_str(suffix),
                None if suffix.is_empty() => {}
                None => args.push(format!("-C{key}={suffix}")),
            }
        }
        args
    }

    fn library(&self, folder: &Path, suffix: &str, tests: bool) -> Vec<String> {
        let mut args = Vec::new();
        let mut all = self
            .args_with(suffix, &format!("{suffix}-library"))
            .into_iter();
        while let Some(arg) = all.next() {
            match arg.as_str() {
                "--crate-type" | "--out-dir" => {
                    all.next();
                }
                "--test" => {}
                _ => args.push(arg),
            }
        }
        args.extend(["--crate-type", "lib", "--out-dir"].map(str::to_owned));
        args.push(folder.display().to_string());
        if tests {
            // The compiler has said all about this code when it compiled the tests in it.
            let same = [
                "--cfg",
                "test",
                "-Aexplicit_builtin_cfgs_in_flags",
                "--cap-lints",
                "allow",
            ];
            args.extend(same.map(str::to_owned));
        }
        args
    }

    /// Runs the compiler, and passes on what it says. Cargo waits for files with the names that it gave, so it hears of
    /// these only.
    fn start(
        &self,
        args: &[String],
        root: &str,
        is_own: bool,
        what: &str,
        done: &mut Done,
    ) -> Result<bool, String> {
        let mut command = Command::new(&self.compiler[0]);
        command.args(&self.compiler[1..]);
        let mut list = None;
        if self.in_file {
            let mut file = tempfile::NamedTempFile::new().map_err(|error| error.to_string())?;
            let text = args.join("\n");
            file.write_all(text.as_bytes())
                .map_err(|error| error.to_string())?;
            command.arg(format!("@{}", file.path().display()));
            list = Some(file);
        } else {
            command.args(args);
        }
        command.stdin(Stdio::piped()).stderr(Stdio::piped());
        let mut compiler = command
            .spawn()
            .map_err(|error| format!("cannot start {}: {error}", self.compiler[0]))?;
        // A compiler that ends before it has read everything says why itself.
        let _ = compiler
            .stdin
            .take()
            .map(|mut input| input.write_all(root.as_bytes()));
        for line in compiler
            .stderr
            .take()
            .map(BufReader::new)
            .into_iter()
            .flat_map(|e| e.split(b'\n'))
        {
            let line = line.map_err(|error| error.to_string())?;
            let text = String::from_utf8_lossy(&line);
            if text.starts_with(r#"{"$message_type":"unused_extern""#) {
                done.unused(&text);
            } else if is_own || !text.starts_with(r#"{"$message_type":"artifact""#) {
                eprintln!("{text}");
            }
        }
        let status = compiler.wait().map_err(|error| error.to_string())?;
        drop(list);
        if status.code().is_none() {
            eprintln!("error: the compiler was stopped at {what} ({status}). If memory ran out, use more slices: cargo knife --slices <number>");
        }
        Ok(status.success())
    }
}

/// How many slices to make at most.
fn slices(modules: &[Module]) -> usize {
    let given = std::env::var(SLICES).unwrap_or_default().parse().ok();
    given.unwrap_or_else(|| {
        let size: u64 = modules.iter().map(|module| module.size).sum();
        usize::try_from(size.div_ceil(SLICE_SIZE)).unwrap_or(1)
    })
}

fn report(line: &str) {
    let file = std::env::var_os(REPORT);
    let file = file.and_then(|file| File::options().append(true).open(file).ok());
    // It is only for the user to read.
    let _ = file.map(|mut file| file.write_all(format!("{line}\n").as_bytes()));
}

/// What the compilers said that Cargo has to get as from one.
#[derive(Default)]
struct Done {
    /// The dependencies that no slice has used so far.
    unused: Option<BTreeSet<String>>,
    lint_level: String,
    /// The files that they read, in the form of a Makefile.
    files: BTreeSet<String>,
    /// The other lines about what they read, such as variables of the environment.
    notes: BTreeSet<String>,
    /// The same for what Cargo knows of.
    own: String,
}

impl Done {
    fn unused(&mut self, message: &str) {
        let Ok(message) = serde_json::from_str::<serde_json::Value>(message) else {
            return;
        };
        let names = message["unused_extern_names"]
            .as_array()
            .into_iter()
            .flatten();
        let names: BTreeSet<String> = names
            .filter_map(|n| n.as_str().map(str::to_owned))
            .collect();
        self.lint_level = message["lint_level"]
            .as_str()
            .unwrap_or("allow")
            .to_string();
        self.unused = Some(match self.unused.take() {
            Some(before) => before.intersection(&names).cloned().collect(),
            None => names,
        });
    }

    /// Reads what a compiler wrote about the files that it read: `<output>: <file> <file>`, once for each output.
    fn read(&mut self, file: &Path, is_own: bool) -> Result<(), String> {
        let text = std::fs::read_to_string(file);
        let text = text.map_err(|error| format!("cannot read {}: {error}", file.display()))?;
        let rule = text.lines().find_map(|line| line.split_once(": "));
        self.files
            .extend(rule.into_iter().flat_map(|(_, files)| words(files)));
        let notes = text.lines().filter(|line| line.starts_with('#'));
        self.notes.extend(notes.map(str::to_owned));
        if is_own {
            self.own = text;
        }
        Ok(())
    }

    fn write(mut self, file: &Path, root: &Path) -> Result<(), String> {
        self.files
            .insert(root.display().to_string().replace(' ', "\\ "));
        let files = self.files.iter().map(String::as_str).collect::<Vec<_>>();
        let outputs = self.own.lines().filter(|line| !line.starts_with('#'));
        let outputs = outputs.filter_map(|line| {
            line.split_once(": ")
                .or(line.strip_suffix(':').map(|l| (l, "")))
        });
        let mut text = String::new();
        for (output, _) in outputs.filter(|(output, _)| !self.files.contains(*output)) {
            text.push_str(&format!("{output}: {}\n\n", files.join(" ")));
        }
        text.extend(files.iter().map(|file| format!("{file}:\n")));
        text.extend(self.notes.iter().map(|note| format!("\n{note}")));
        text.push('\n');
        std::fs::write(file, text)
            .map_err(|error| format!("cannot write {}: {error}", file.display()))?;
        if let Some(unused) = self.unused {
            let message = serde_json::json!({
                "$message_type": "unused_extern",
                "lint_level": self.lint_level,
                "unused_extern_names": unused,
            });
            eprintln!("{message}");
        }
        Ok(())
    }
}

/// The files in a rule of a Makefile, where a space in a name has a backslash before it.
fn words(files: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut goes_on = false;
    for word in files.split(' ').filter(|word| !word.is_empty()) {
        match out.last_mut().filter(|_| goes_on) {
            Some(last) => {
                last.push(' ');
                last.push_str(word);
            }
            None => out.push(word.to_string()),
        }
        goes_on = word.ends_with('\\');
    }
    out
}

/// The program that Cargo runs as the tests of the crate. It runs those with the tests of each slice.
const ALL_TESTS: &str = r#"#![allow(warnings)]
fn main() {
    let this = std::env::current_exe().unwrap();
    let name = this.file_stem().unwrap().to_str().unwrap();
    let mut failed = false;
    for part in 1..=PARTS {
        let program = this.with_file_name(format!("{name}-{part}{}", std::env::consts::EXE_SUFFIX));
        let mut tests = std::process::Command::new(&program);
        match tests.args(std::env::args_os().skip(1)).status() {
            Ok(status) => failed |= !status.success(),
            Err(error) => panic!("cannot start {}: {error}", program.display()),
        }
    }
    if failed {
        std::process::exit(101);
    }
}
"#;
