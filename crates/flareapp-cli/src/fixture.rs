//! Builds a small Rust program with `rustc` for tests, with its debug
//! information in a separate file, the way the user guide asks.

use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

/// A built program in a temporary folder. The folder is removed on drop.
pub(crate) struct Build {
    pub(crate) folder: TempDir,
    pub(crate) binary: PathBuf,
    pub(crate) debug_file: PathBuf,
}

pub(crate) fn build() -> Build {
    build_with(&[])
}

/// Builds the program with `extra` arguments for `rustc` after the defaults.
pub(crate) fn build_with(extra: &[&str]) -> Build {
    let folder = tempfile::tempdir().unwrap();
    let source = folder.path().join("main.rs");
    std::fs::write(&source, "fn main() { println!(\"Hello, Flare!\"); }\n").unwrap();

    let binary = folder
        .path()
        .join(format!("fixture{}", std::env::consts::EXE_SUFFIX));

    let mut rustc = Command::new("rustc");
    rustc
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .args(["-C", "debuginfo=2"])
        .args(platform_arguments())
        .args(extra);
    run(&mut rustc);

    let debug_file = split_debug_file(&binary);

    Build {
        folder,
        binary,
        debug_file,
    }
}

#[cfg(target_os = "macos")]
fn platform_arguments() -> &'static [&'static str] {
    &["-C", "split-debuginfo=packed"]
}

#[cfg(target_os = "linux")]
fn platform_arguments() -> &'static [&'static str] {
    &["-C", "link-arg=-Wl,--build-id"]
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn platform_arguments() -> &'static [&'static str] {
    &[]
}

/// Returns the `.dSYM` that `split-debuginfo = "packed"` makes.
#[cfg(target_os = "macos")]
fn split_debug_file(binary: &Path) -> PathBuf {
    let mut bundle = binary.as_os_str().to_owned();
    bundle.push(".dSYM");

    PathBuf::from(bundle).join("Contents/Resources/DWARF/fixture")
}

/// Moves the debug information to a `.debug` file with `objcopy`, like the
/// user guide does, and strips the binary.
#[cfg(target_os = "linux")]
fn split_debug_file(binary: &Path) -> PathBuf {
    let debug_file = binary.with_extension("debug");
    run(Command::new("objcopy")
        .arg("--only-keep-debug")
        .arg(binary)
        .arg(&debug_file));
    run(Command::new("objcopy")
        .args(["--strip-debug", "--strip-unneeded"])
        .arg(binary));
    run(Command::new("objcopy")
        .arg(format!("--add-gnu-debuglink={}", debug_file.display()))
        .arg(binary));

    debug_file
}

/// Returns the `.pdb` that the MSVC linker writes next to the binary.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn split_debug_file(binary: &Path) -> PathBuf {
    binary.with_extension("pdb")
}

fn run(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{command:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
