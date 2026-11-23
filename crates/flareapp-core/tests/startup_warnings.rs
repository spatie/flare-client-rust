//! Checks that the Flare client prints the warnings about the environment
//! variables when debug is on.
//!
//! Each test runs this test binary again in a child process, with the
//! environment variables set. The test then reads the stderr output of the child
//! process, because the warnings go to stderr.

#![expect(clippy::unwrap_used, reason = "a panic is a clear failure in a test")]

use std::env;
use std::process::Command;

use flareapp_core::{Client, Config};

/// The environment variable that tells the child process how to start the Flare
/// client: `start` for [`Client::start`], or `init` for [`flareapp_core::init`].
const START_WITH: &str = "FLAREAPP_TEST_START_WITH";

/// The warning for the value `grpc` of `OTEL_EXPORTER_OTLP_PROTOCOL`.
const WARNING: &str = "OTEL_EXPORTER_OTLP_PROTOCOL is not http/protobuf or http/json";

/// Starts the Flare client in the child process. Without the variable
/// [`START_WITH`], this test does nothing.
#[test]
fn child_process() {
    match env::var(START_WITH).as_deref() {
        Ok("start") => {
            let _ = Client::start(Config::new());
        }
        Ok("init") => {
            let _flare = flareapp_core::init(Config::new());
        }
        _ => {}
    }
}

/// Runs the test [`child_process`] in a new process, with debug on and without
/// an API key. Returns the stderr output of the child process.
fn stderr_of_child(start_with: &str) -> String {
    let folder = tempfile::tempdir().unwrap();
    let output = Command::new(env::current_exe().unwrap())
        .args(["child_process", "--exact", "--nocapture"])
        .current_dir(folder.path())
        .env(START_WITH, start_with)
        .env("FLARE_DEBUG", "1")
        .env("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc")
        .env_remove("FLARE_KEY")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");

    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn client_start_prints_the_warnings_without_an_api_key() {
    let stderr = stderr_of_child("start");

    assert_eq!(stderr.matches(WARNING).count(), 1, "{stderr}");
}

#[test]
fn init_prints_each_warning_once() {
    let stderr = stderr_of_child("init");

    assert_eq!(stderr.matches(WARNING).count(), 1, "{stderr}");
}
