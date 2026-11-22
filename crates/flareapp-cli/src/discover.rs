//! Finds the debug files in the paths that the user gives.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::bail;
use walkdir::{DirEntry, WalkDir};

use crate::debug_file::{self, DebugObject, Missing};

/// Folders in a Cargo profile folder, like `target/release`, that hold
/// intermediate files: copies of the binaries, build scripts and tests. Cargo
/// puts the binaries, `.dSYM` bundles and `.pdb` files that matter in the
/// profile folder itself, sometimes as a symlink into `deps`.
const CARGO_INTERMEDIATE_FOLDERS: &[&str] =
    &["deps", "build", "incremental", ".fingerprint", "examples"];

/// The debug files that a search found.
#[derive(Debug, Default)]
pub(crate) struct Found {
    /// The debug objects that Flare can use, one per debug ID.
    pub(crate) usable: Vec<DebugObject>,
    /// The debug objects that Flare cannot use, with the reason.
    pub(crate) skipped: Vec<(DebugObject, Missing)>,
    /// The files that can't be read or parsed, like a broken symlink or a
    /// truncated binary, with the reason.
    pub(crate) unreadable: Vec<(PathBuf, String)>,
}

/// Finds the debug files in `paths`. A path can be a file or a folder.
///
/// # Errors
///
/// Fails when a path does not exist. A file that can't be read or parsed is
/// listed in [`Found::unreadable`], so one bad file doesn't stop the upload of the
/// others.
pub(crate) fn find(paths: &[PathBuf]) -> anyhow::Result<Found> {
    let mut files = Vec::new();
    let mut unreadable = Vec::new();
    for path in paths {
        if !path.exists() {
            bail!("{} does not exist", path.display());
        }

        for entry in WalkDir::new(path)
            .follow_links(true)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|entry| !is_cargo_intermediate_folder(entry))
        {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    let failed = error.path().unwrap_or(path).to_owned();
                    let reason = error
                        .io_error()
                        .map_or_else(|| error.to_string(), ToString::to_string);
                    unreadable.push((failed, reason));
                    continue;
                }
            };

            if entry.file_type().is_file() {
                match debug_file::read(entry.path()) {
                    Ok(objects) => files.extend(objects),
                    Err(error) => {
                        let reason = error.root_cause().to_string();
                        unreadable.push((entry.path().to_owned(), reason));
                    }
                }
            }
        }
    }

    Ok(Found {
        unreadable,
        ..sort(files)
    })
}

/// Splits `files` into usable and skipped files, and keeps one usable file per
/// debug ID.
///
/// A skipped file with the same debug ID as a usable file is left out. On
/// macOS, the binary has no debug information, but its `.dSYM` bundle does,
/// and both have the same debug ID.
fn sort(files: Vec<DebugObject>) -> Found {
    let mut found = Found::default();
    let mut seen = HashSet::new();

    let (usable, skipped): (Vec<_>, Vec<_>) = files
        .into_iter()
        .map(|file| {
            let missing = file.missing();
            (file, missing)
        })
        .partition(|(_, missing)| missing.is_none());

    for (file, _) in usable {
        if seen.insert(file.debug_id) {
            found.usable.push(file);
        }
    }

    for (file, missing) in skipped {
        if let Some(missing) = missing
            && seen.insert(file.debug_id)
        {
            found.skipped.push((file, missing));
        }
    }

    found
}

fn is_cargo_intermediate_folder(entry: &DirEntry) -> bool {
    entry.depth() > 0
        && entry.file_type().is_dir()
        && entry
            .file_name()
            .to_str()
            .is_some_and(|name| CARGO_INTERMEDIATE_FOLDERS.contains(&name))
        && entry.path().parent().is_some_and(is_cargo_profile_folder)
}

/// Cargo puts a `.cargo-lock` file in each profile folder, like `target/debug`.
fn is_cargo_profile_folder(folder: &Path) -> bool {
    folder.join(".cargo-lock").is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;

    #[test]
    fn finds_the_debug_file_of_a_build() {
        let build = fixture::build();

        let found = find(&[build.folder.path().to_owned()]).unwrap();

        let paths: Vec<_> = found.usable.iter().map(|file| &file.path).collect();
        assert_eq!(paths, [&build.debug_file]);
        assert!(found.skipped.is_empty(), "{:?}", found.skipped);
    }

    #[test]
    fn keeps_one_file_per_debug_id() {
        let build = fixture::build();
        let folder = build.folder.path().to_owned();

        let found = find(&[folder.clone(), folder]).unwrap();

        assert_eq!(found.usable.len(), 1);
    }

    #[test]
    fn skips_intermediate_folders_of_cargo() {
        let build = fixture::build();
        let target = tempfile::tempdir().unwrap();
        std::fs::write(target.path().join(".cargo-lock"), "").unwrap();
        std::fs::rename(build.folder.path(), target.path().join("deps")).unwrap();

        let found = find(&[target.path().to_owned()]).unwrap();

        assert!(found.usable.is_empty());
    }

    #[test]
    #[cfg(unix)]
    fn follows_symlinks_into_intermediate_folders() {
        let build = fixture::build();
        let target = tempfile::tempdir().unwrap();
        std::fs::write(target.path().join(".cargo-lock"), "").unwrap();
        std::fs::rename(build.folder.path(), target.path().join("deps")).unwrap();
        std::os::unix::fs::symlink("deps", target.path().join("app")).unwrap();

        let found = find(&[target.path().to_owned()]).unwrap();

        assert_eq!(found.usable.len(), 1);
    }

    #[test]
    fn searches_a_folder_named_like_a_cargo_folder_outside_cargo() {
        let build = fixture::build();
        let parent = tempfile::tempdir().unwrap();
        std::fs::rename(build.folder.path(), parent.path().join("build")).unwrap();

        let found = find(&[parent.path().to_owned()]).unwrap();

        assert_eq!(found.usable.len(), 1);
    }

    #[test]
    #[cfg(unix)]
    fn skips_files_that_cannot_be_read() {
        let build = fixture::build();
        let folder = build.folder.path();
        std::os::unix::fs::symlink("gone", folder.join("old-app")).unwrap();
        let debug_file = std::fs::read(&build.debug_file).unwrap();
        std::fs::write(folder.join("broken"), debug_file.get(..64).unwrap()).unwrap();

        let found = find(&[folder.to_owned()]).unwrap();

        assert_eq!(found.usable.len(), 1);
        let names: Vec<_> = found
            .unreadable
            .iter()
            .map(|(path, _)| path.file_name().unwrap())
            .collect();
        assert_eq!(names, ["broken", "old-app"]);
    }

    #[test]
    fn fails_for_a_path_that_does_not_exist() {
        let error = find(&[PathBuf::from("does/not/exist")]).unwrap_err();

        assert_eq!(error.to_string(), "does/not/exist does not exist");
    }
}
