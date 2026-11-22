//! Build script. Saves the version of the Rust compiler, so the client can send it
//! as `process.runtime.version` and `flare.language.version`.

use std::env;
use std::process::Command;

fn main() {
    let rustc = env::var("RUSTC").unwrap_or_else(|_| "rustc".to_owned());

    // `rustc --version` prints "rustc 1.99.0 (b940084d7 2026-09-28)".
    let version = Command::new(rustc)
        .arg("--version")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|output| output.split_whitespace().nth(1).map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_owned());

    println!("cargo::rustc-env=FLARE_RUSTC_VERSION={version}");
    println!("cargo::rerun-if-env-changed=RUSTC");
}
