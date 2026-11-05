//! The `flareapp` command-line tool. It finds the debug files of a Rust build,
//! so Flare can resolve the stack traces of a stripped binary.
//!
//! See `docs/symbol-uploader.md` for the plan. Uploading needs an endpoint in
//! Flare that does not exist yet, so only `--dry-run` works for now.

#![expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "A command-line tool prints its results."
)]

mod debug_file;
mod discover;
#[cfg(test)]
mod fixture;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::bail;
use clap::{Parser, Subcommand};

use crate::debug_file::DebugFile;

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
    /// Finds the debug files of a build and uploads them to Flare.
    UploadDebugFiles {
        /// The files or folders to search.
        #[arg(default_value = "target/release")]
        paths: Vec<PathBuf>,
        /// Lists the files without uploading them.
        #[arg(long)]
        dry_run: bool,
    },
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Check { file } => check(&file),
        Command::UploadDebugFiles { paths, dry_run } => upload_debug_files(&paths, dry_run),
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
    let files = debug_file::read(path)?;
    if files.is_empty() {
        bail!(
            "{} is not a binary or debug file that Flare can read",
            path.display()
        );
    }

    for file in files {
        print_details(&file);
    }

    Ok(())
}

fn print_details(file: &DebugFile) {
    let yes_no = |value: bool| if value { "yes" } else { "no" };

    println!("{}", file.path.display());
    println!("  format        {}", file.format);
    println!("  kind          {}", file.kind.human_name());
    println!("  architecture  {}", file.arch);
    println!("  debug ID      {}", file.debug_id);
    match &file.code_id {
        Some(code_id) => println!("  code ID       {code_id}"),
        None => println!("  code ID       none"),
    }
    println!("  symbols       {}", yes_no(file.has_symbols));
    println!("  debug info    {}", yes_no(file.has_debug_info));
    println!("  unwind info   {}", yes_no(file.has_unwind_info));
    println!("  sources       {}", yes_no(file.has_sources));

    match file.missing() {
        Some(missing) => println!("  Flare cannot use this file: {missing}."),
        None => println!("  Flare can use this file."),
    }
}

fn upload_debug_files(paths: &[PathBuf], dry_run: bool) -> anyhow::Result<()> {
    let found = discover::find(paths)?;

    for (file, missing) in &found.skipped {
        println!("skipped  {}: {missing}", file.path.display());
    }

    if found.usable.is_empty() {
        bail!("found no debug files that Flare can use");
    }

    if !dry_run {
        bail!(
            "Flare has no upload endpoint for debug files yet. \
             Run with --dry-run to see which files the tool would upload."
        );
    }

    for file in &found.usable {
        println!(
            "would upload  {}  ({}, {})",
            file.path.display(),
            file.debug_id,
            file.arch
        );
    }

    Ok(())
}
