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

    for (file, missing) in &found.skipped {
        println!("skipped           {}: {missing}", file.path.display());
    }
    for (path, reason) in &found.unreadable {
        println!(
            "skipped           {}: cannot read it ({reason})",
            path.display()
        );
    }

    if found.usable.is_empty() {
        bail!("found no debug files that Flare can use");
    }

    if dry_run {
        for file in &found.usable {
            println!(
                "would upload      {}  ({}, {})",
                file.path.display(),
                file.debug_id,
                file.arch
            );
        }
        return Ok(());
    }

    let key = std::env::var("FLARE_KEY")
        .ok()
        .map(|key| key.trim().to_owned())
        .filter(|key| !key.is_empty())
        .context("set FLARE_KEY to the private API key of your Flare project")?;

    // Holds the compressed copies until the upload is done, and removes them after.
    let temp_folder = tempfile::tempdir().context("cannot create a temporary folder")?;
    let files = upload::describe(&found.usable, temp_folder.path())?;
    let api = upload::UreqApi::new(endpoint, key);
    upload::upload(&api, &files, &mut io::stdout().lock())?;

    Ok(())
}
