//! The `flareapp` command-line tool. It finds the debug files of a Rust build and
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

use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};

use crate::debug_file::DebugObject;
use crate::discover::Found;

#[derive(Debug, Parser)]
#[command(
    name = "flareapp",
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
    /// Finds the debug files of a build and uploads the ones Flare doesn't have.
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
    let result = match Cli::parse().command {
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

fn check(path: &Path) -> anyhow::Result<()> {
    let objects = debug_file::read(path)?;
    if objects.is_empty() {
        bail!(
            "{} is not a binary or debug file that Flare can read",
            path.display()
        );
    }

    for object in objects {
        print_details(&object);
    }

    Ok(())
}

fn print_details(object: &DebugObject) {
    let yes_no = |value: bool| if value { "yes" } else { "no" };

    println!("{}", object.path.display());
    println!("  format        {}", object.format);
    println!("  kind          {}", object.kind.human_name());
    println!("  architecture  {}", object.arch);
    println!("  debug ID      {}", object.debug_id);
    match &object.code_id {
        Some(code_id) => println!("  code ID       {code_id}"),
        None => println!("  code ID       none"),
    }
    println!("  symbols       {}", yes_no(object.has_symbols));
    println!("  debug info    {}", yes_no(object.has_debug_info));
    println!("  unwind info   {}", yes_no(object.has_unwind_info));
    println!("  sources       {}", yes_no(object.has_sources));

    match object.missing() {
        Some(missing) => println!("  Flare cannot use this file: {missing}."),
        None => println!("  Flare can use this file."),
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

/// Prints one line for each debug object that the upload would send, for a dry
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
    std::env::var("FLARE_KEY")
        .ok()
        .map(|key| key.trim().to_owned())
        .filter(|key| !key.is_empty())
        .context("set FLARE_KEY to the private API key of your Flare project")
}
