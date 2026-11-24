//! The `cargo flareapp` command. It finds the debug files of a Rust build and
//! uploads them, so Flare can resolve the stack traces of a stripped binary.
//!
//! See `docs/symbol-uploader.md` for the plan.

#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "A command-line tool prints its results."
)]

mod debug_file;
mod discover;
#[cfg(test)]
mod fixture;
mod upload;

use std::env;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};

use crate::debug_file::DebugObject;
use crate::discover::Found;

#[derive(Debug, Parser)]
#[command(
    name = "cargo-flareapp",
    bin_name = "cargo flareapp",
    version,
    about = "Uploads the debug files of Rust builds to Flare."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Shows what Flare reads from one debug file.
    Check {
        /// The binary or debug file to check.
        file: PathBuf,
    },
    /// Finds the debug files of a build and uploads the ones that Flare does not have.
    ///
    /// Needs the private API key of your Flare project in `FLARE_KEY`.
    UploadDebugFiles {
        /// The files or folders to search.
        #[arg(default_value = "target/release")]
        paths: Vec<PathBuf>,
        /// Lists the files without uploading them.
        #[arg(long)]
        dry_run: bool,
        /// The Flare URL to upload to.
        #[arg(long, default_value = upload::DEFAULT_ENDPOINT)]
        endpoint: String,
    },
}

fn main() -> ExitCode {
    let args = without_cargo_argument(env::args_os().collect());
    let result = match Cli::parse_from(args).command {
        Command::Check { file } => check(&file),
        Command::UploadDebugFiles {
            paths,
            dry_run,
            endpoint,
        } => upload_debug_files(&paths, dry_run, &endpoint),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

/// Removes the `flareapp` argument that Cargo adds.
///
/// Cargo runs `cargo flareapp check app` as `cargo-flareapp flareapp check app`.
/// A direct run of the binary, like `cargo-flareapp check app`, has no such argument.
fn without_cargo_argument(mut args: Vec<OsString>) -> Vec<OsString> {
    if args.get(1).is_some_and(|arg| arg == "flareapp") {
        args.remove(1);
    }

    args
}

fn check(path: &Path) -> anyhow::Result<()> {
    let objects = debug_file::read(path)?;
    if objects.is_empty() {
        bail!(
            "{} is not a binary or debug file that Flare can read",
            path.display()
        );
    }

    let mut out = io::stdout().lock();
    for object in objects {
        print_details(&object, &mut out)?;
    }

    Ok(())
}

/// Writes what Flare reads from `object` to `out`, one fact per line, and says
/// whether Flare can use it.
fn print_details<W: Write>(object: &DebugObject, out: &mut W) -> io::Result<()> {
    let yes_no = |value: bool| if value { "yes" } else { "no" };

    writeln!(out, "{}", object.path.display())?;
    writeln!(out, "  format        {}", object.format)?;
    writeln!(out, "  kind          {}", object.kind.human_name())?;
    writeln!(out, "  architecture  {}", object.arch)?;
    writeln!(out, "  debug ID      {}", object.debug_id)?;
    match &object.code_id {
        Some(code_id) => writeln!(out, "  code ID       {code_id}")?,
        None => writeln!(out, "  code ID       none")?,
    }
    writeln!(out, "  symbols       {}", yes_no(object.has_symbols))?;
    writeln!(out, "  debug info    {}", yes_no(object.has_debug_info))?;
    writeln!(out, "  unwind info   {}", yes_no(object.has_unwind_info))?;
    writeln!(out, "  sources       {}", yes_no(object.has_sources))?;

    match object.missing() {
        Some(missing) => writeln!(out, "  Flare cannot use this file: {missing}."),
        None => writeln!(out, "  Flare can use this file."),
    }
}

fn upload_debug_files(paths: &[PathBuf], dry_run: bool, endpoint: &str) -> anyhow::Result<()> {
    let found = discover::find(paths)?;
    print_skipped(&found);
    if found.usable.is_empty() {
        bail!("found no debug files that Flare can use");
    }

    if dry_run {
        print_planned(&found.usable);
        return Ok(());
    }

    let key = api_key()?;
    let prepared = upload::prepare(&found.usable)?;
    let api = upload::UreqApi::new(endpoint, key);
    // An outage of Flare only prints a warning, so the command succeeds with
    // either outcome.
    upload::upload(&api, &prepared.files, &mut io::stdout().lock())?;

    Ok(())
}

/// Prints one line for each file that the upload leaves out, with the reason.
fn print_skipped(found: &Found) {
    for (object, missing) in &found.skipped {
        let text = format!("{}: {missing}", object.path.display());
        println!("{}", upload::output_line("skipped", text));
    }
    for (path, reason) in &found.unreadable {
        let text = format!("{}: cannot read it ({reason})", path.display());
        println!("{}", upload::output_line("skipped", text));
    }
}

/// Prints one line for each debug object that a real upload sends, for a dry
/// run.
fn print_planned(objects: &[DebugObject]) {
    for object in objects {
        let text = format!(
            "{}  ({}, {})",
            object.path.display(),
            object.debug_id,
            object.arch
        );
        println!("{}", upload::output_line("would upload", text));
    }
}

/// Returns the private API key of the Flare project, from `FLARE_KEY`.
///
/// # Errors
///
/// Fails when `FLARE_KEY` is not set, or holds only spaces.
fn api_key() -> anyhow::Result<String> {
    env::var("FLARE_KEY")
        .ok()
        .map(|key| key.trim().to_owned())
        .filter(|key| !key.is_empty())
        .context("set FLARE_KEY to the private API key of your Flare project")
}

#[cfg(test)]
mod tests {
    use debugid::CodeId;

    use super::*;
    use crate::fixture;

    const DEBUG_ID: &str = "1c877035-9424-3a67-aa37-a2c7360781ed";

    fn os_args(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn cargo_flareapp_removes_the_argument_that_cargo_adds() {
        let args = os_args(&["cargo-flareapp", "flareapp", "check", "app"]);

        assert_eq!(
            without_cargo_argument(args),
            os_args(&["cargo-flareapp", "check", "app"])
        );
    }

    #[test]
    fn a_direct_run_keeps_all_arguments() {
        let args = os_args(&["cargo-flareapp", "check", "flareapp"]);

        assert_eq!(without_cargo_argument(args.clone()), args);
    }

    /// Runs [`print_details`] for `object` and returns what it wrote.
    fn details(object: &DebugObject) -> String {
        let mut out = Vec::new();
        print_details(object, &mut out).unwrap();

        String::from_utf8(out).unwrap()
    }

    #[test]
    fn check_prints_what_flare_reads_from_an_object() {
        let object = DebugObject {
            code_id: Some(CodeId::new("1c87703594243a67aa37a2c7360781ed".to_owned())),
            ..fixture::object("app.dSYM/Contents/Resources/DWARF/app", DEBUG_ID)
        };

        let output = details(&object);

        let lines: Vec<&str> = output.lines().collect();
        assert_eq!(
            lines,
            [
                "app.dSYM/Contents/Resources/DWARF/app",
                "  format        macho",
                "  kind          debug companion",
                "  architecture  arm64",
                "  debug ID      1c877035-9424-3a67-aa37-a2c7360781ed",
                "  code ID       1c87703594243a67aa37a2c7360781ed",
                "  symbols       yes",
                "  debug info    yes",
                "  unwind info   yes",
                "  sources       no",
                "  Flare can use this file.",
            ]
        );
    }

    #[test]
    fn check_prints_none_for_an_object_without_a_code_id() {
        let object = fixture::object("app", DEBUG_ID);

        let output = details(&object);

        assert!(output.contains("\n  code ID       none\n"), "{output}");
    }

    #[test]
    fn check_explains_why_flare_cannot_use_an_object() {
        let object = DebugObject {
            has_debug_info: false,
            ..fixture::object("app", DEBUG_ID)
        };

        let output = details(&object);

        assert!(
            output
                .ends_with("\n  Flare cannot use this file: the file has no debug information.\n"),
            "{output}"
        );
    }
}
