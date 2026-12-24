//! `cargo knife build` in place of `cargo build`: compiles a large generated crate in slices, one after the other, so
//! that it takes less memory. Cargo and everything else see one crate. The README says how, and what the crate has to
//! be like.

mod compile;
mod root;

use clap::Parser;
use std::ffi::OsString;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

#[derive(Parser)]
#[command(name = "cargo knife", bin_name = "cargo knife", version, about)]
#[command(override_usage = "cargo knife [--slices <NUMBER>] <CARGO COMMAND> [ARGUMENTS]...")]
struct Args {
    /// The most slices to cut a crate into (default: one for each 3 MB of its source).
    #[arg(long, value_name = "NUMBER")]
    slices: Option<NonZeroUsize>,
    /// The Cargo command and its arguments: `build --release`, `test`, `clippy`, `nextest run` and so on.
    #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
    cargo: Vec<OsString>,
}

fn main() -> ExitCode {
    let mut args: Vec<OsString> = std::env::args_os().collect();
    // Cargo gives a command its own name first.
    let is_command = args.get(1).is_some_and(|arg| arg == "knife");
    let result = if std::env::var_os(compile::SLICES).is_some() && !is_command {
        compile::run(&args[1..])
    } else {
        if is_command {
            args.remove(1);
        }
        command(&Args::parse_from(args))
    };
    result.unwrap_or_else(|message| {
        eprintln!("error: {message}");
        ExitCode::from(1)
    })
}

/// Runs Cargo with this program in front of the compiler.
fn command(args: &Args) -> Result<ExitCode, String> {
    let this = std::env::current_exe().map_err(|error| error.to_string())?;
    let report = tempfile::NamedTempFile::new().map_err(|error| error.to_string())?;
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(&cargo);
    command.args(&args.cargo);
    let slices = args.slices.map(|slices| slices.to_string());
    command.env(compile::SLICES, slices.unwrap_or_default());
    command.env(compile::REPORT, report.path());
    if let Some(wrapper) = wrapper().filter(|wrapper| Path::new(wrapper) != this) {
        command.env(compile::WRAPPER, wrapper);
    }
    command.env("RUSTC_WRAPPER", &this);
    let status = command
        .status()
        .map_err(|error| format!("cannot start {}: {error}", cargo.display()))?;
    let lines = std::fs::read_to_string(report.path()).unwrap_or_default();
    if !lines.is_empty() {
        let lines: Vec<&str> = lines.lines().collect();
        eprintln!("cargo-knife: compiled {}", lines.join(", "));
    }
    let code = status.code().and_then(|code| u8::try_from(code).ok());
    Ok(ExitCode::from(code.unwrap_or(1)))
}

/// The program that Cargo would run the compiler with, such as sccache.
fn wrapper() -> Option<OsString> {
    let set = ["RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER"];
    if let Some(wrapper) = set.into_iter().find_map(std::env::var_os) {
        return Some(wrapper).filter(|wrapper| !wrapper.is_empty());
    }
    let here = std::env::current_dir().ok()?;
    let home = std::env::var_os("CARGO_HOME").map(PathBuf::from);
    let home = home.or_else(|| Some(std::env::home_dir()?.join(".cargo")));
    let folders = here.ancestors().map(|folder| folder.join(".cargo"));
    folders.chain(home).find_map(|folder| {
        let read = |name: &str| std::fs::read_to_string(folder.join(name)).ok();
        let config: toml::Table = read("config")
            .or_else(|| read("config.toml"))?
            .parse()
            .ok()?;
        let wrapper = config.get("build")?.get("rustc-wrapper")?.as_str()?;
        match Path::new(wrapper).components().count() {
            1 => Some(wrapper.into()),
            // Such a path starts where the folder of the configuration is.
            _ => Some(folder.parent()?.join(wrapper).into_os_string()),
        }
    })
}
