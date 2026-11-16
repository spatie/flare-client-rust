//! Turns the source paths that Rust gives report locations into the absolute
//! paths that the debug info of a stack trace has.
//!
//! `Location::file()` and `file!()` are relative to the root of the Cargo
//! workspace, like `crates/app/src/main.rs`. The debug info joins the same path
//! with the folder the build ran in. Without this, Flare sees two different files
//! for one place, and puts the same error in two groups.

use std::path::Path;

/// Finds the root of the Cargo workspace from the folder of a crate's
/// `Cargo.toml` and a `file!()` path in that crate. Not part of the public API:
/// `flareapp::config!` calls it.
///
/// With `manifest_dir` `/code/shop/crates/app` and `file` `crates/app/src/main.rs`,
/// the root is `/code/shop`. A crate outside a workspace is its own root.
#[doc(hidden)]
pub fn workspace_root(manifest_dir: &str, file: &str) -> String {
    let manifest_dir = Path::new(manifest_dir);
    let file = Path::new(file);

    // The root is the shortest folder for which the rest of `manifest_dir` is the
    // start of `file`.
    manifest_dir
        .ancestors()
        .filter(|root| {
            manifest_dir
                .strip_prefix(root)
                .is_ok_and(|member| !member.as_os_str().is_empty() && file.starts_with(member))
        })
        .last()
        .unwrap_or(manifest_dir)
        .to_string_lossy()
        .into_owned()
}

/// Joins a relative `file` with the workspace root. Absolute paths, like the
/// files of dependencies, stay the same.
pub(crate) fn absolute(workspace_root: Option<&str>, file: &str) -> String {
    match workspace_root {
        Some(root) if Path::new(file).is_relative() => {
            Path::new(root).join(file).to_string_lossy().into_owned()
        }
        _ => file.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crate_outside_a_workspace_is_its_own_root() {
        assert_eq!(workspace_root("/code/shop", "src/main.rs"), "/code/shop");
    }

    #[test]
    fn finds_the_root_of_a_workspace_member() {
        assert_eq!(
            workspace_root("/code/shop/crates/app", "crates/app/src/main.rs"),
            "/code/shop"
        );
    }

    #[test]
    fn files_outside_src_have_the_same_root() {
        assert_eq!(
            workspace_root("/code/shop/crates/app", "crates/app/examples/demo.rs"),
            "/code/shop"
        );
    }

    #[test]
    fn falls_back_to_the_crate_folder_for_absolute_files() {
        assert_eq!(
            workspace_root("/code/shop", "/code/shop/target/out/generated.rs"),
            "/code/shop"
        );
    }

    #[test]
    fn relative_files_are_joined_with_the_root() {
        let file = absolute(Some("/code/shop"), "crates/app/src/main.rs");

        // `Path` compares components, so the `\` that Windows joins with matches `/`.
        assert_eq!(
            Path::new(&file),
            Path::new("/code/shop/crates/app/src/main.rs")
        );
    }

    #[test]
    fn absolute_files_stay_the_same() {
        let file = "/home/me/.cargo/registry/src/axum-0.8.9/src/routing/mod.rs";

        assert_eq!(absolute(Some("/code/shop"), file), file);
    }

    #[test]
    fn relative_files_stay_the_same_without_a_root() {
        assert_eq!(absolute(None, "src/main.rs"), "src/main.rs");
    }
}
