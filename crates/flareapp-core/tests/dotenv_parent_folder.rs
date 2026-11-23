//! Checks that `Config::new` does not read a `.env` file in a parent folder.
//!
//! The test changes the current folder of the process. So this file holds only
//! one test, and Cargo runs the test in a process of its own.

#![cfg(feature = "dotenv")]

use std::env;
use std::fs;

use flareapp_core::Config;

#[test]
fn config_new_does_not_read_the_env_file_of_a_parent_folder() {
    let parent = tempfile::tempdir().unwrap();
    fs::write(
        parent.path().join(".env"),
        "FLARE_ENDPOINT=https://parent.test\n",
    )
    .unwrap();
    let app = parent.path().join("app");
    fs::create_dir(&app).unwrap();
    let original = env::current_dir().unwrap();

    env::set_current_dir(&app).unwrap();
    let config = format!("{:?}", Config::new());
    env::set_current_dir(original).unwrap();

    assert!(config.contains("endpoint: "), "{config}");
    assert!(!config.contains("parent.test"), "{config}");
}
