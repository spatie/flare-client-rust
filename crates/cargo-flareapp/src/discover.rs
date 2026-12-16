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
#[derive(Debug)]
pub(crate) struct Found {
    /// The debug objects that Flare can use, one per debug ID.
    pub(crate) usable: Vec<DebugObject>,
    /// The debug objects that Flare cannot use, with the reason.
    pub(crate) skipped: Vec<(DebugObject, Missing)>,
    /// The files that cannot be read or parsed, like a broken symlink or a
    /// truncated binary, with the reason.
    pub(crate) unreadable: Vec<(PathBuf, String)>,
}

/// Finds the debug files in `paths`. A path can be a file or a folder.
///
/// # Errors
///
/// Fails when a path does not exist. A file that cannot be read or parsed is
/// listed in [`Found::unreadable`], so one bad file does not stop the upload of
/// the others.
pub(crate) fn find(paths: &[PathBuf]) -> anyhow::Result<Found> {
    let mut objects = Vec::new();
    let mut unreadable = Vec::new();
    for path in paths {
        if !path.exists() {
            bail!("{} does not exist", path.display());
        }

        for entry in walk(path) {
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
            if !entry.file_type().is_file() {
                continue;
            }

            match debug_file::read(entry.path()) {
                Ok(objects_in_file) => objects.extend(objects_in_file),
                Err(error) => {
                    let reason = error.root_cause().to_string();
                    unreadable.push((entry.path().to_owned(), reason));
                }
            }
        }
    }

    unreadable.sort_by(|(left, _), (right, _)| left.cmp(right));
    let (usable, skipped) = split_by_debug_id(objects);

    Ok(Found {
        usable,
        skipped,
        unreadable,
    })
}

/// Walks `path` and follows symlinks. Leaves out the intermediate folders of
/// Cargo, see [`CARGO_INTERMEDIATE_FOLDERS`].
fn walk(path: &Path) -> impl Iterator<Item = Result<DirEntry, walkdir::Error>> {
    WalkDir::new(path)
        .follow_links(true)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| !is_cargo_intermediate_folder(entry))
}

/// Splits `objects` into the usable objects and the skipped objects, and keeps
/// one object per debug ID. Returns `(usable, skipped)`.
///
/// A skipped object with the same debug ID as a usable object is left out. On
/// macOS, the binary has no debug information, but its `.dSYM` bundle does,
/// and both have the same debug ID.
fn split_by_debug_id(objects: Vec<DebugObject>) -> (Vec<DebugObject>, Vec<(DebugObject, Missing)>) {
    let mut usable = Vec::new();
    let mut skipped = Vec::new();
    for object in objects {
        match object.missing() {
            None => usable.push(object),
            Some(missing) => skipped.push((object, missing)),
        }
    }

    let mut seen = HashSet::new();
    usable.retain(|object| seen.insert(object.debug_id));
    skipped.retain(|(object, _)| seen.insert(object.debug_id));

    (usable, skipped)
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
    use tempfile::TempDir;

    use super::*;
    use crate::fixture::{self, Build};

    /// Makes a Cargo profile folder, like `target/release`, and moves `build`
    /// into its `deps` folder.
    fn profile_with_build_in_deps(build: &Build) -> TempDir {
        let profile = tempfile::tempdir().unwrap();
        std::fs::write(profile.path().join(".cargo-lock"), "").unwrap();
        std::fs::rename(build.folder.path(), profile.path().join("deps")).unwrap();

        profile
    }

    #[test]
    fn finds_the_debug_file_of_a_build() {
        let build = fixture::build();

        let found = find(&[build.folder.path().to_owned()]).unwrap();

        let paths: Vec<_> = found.usable.iter().map(|object| &object.path).collect();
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
        let profile = profile_with_build_in_deps(&build);

        let found = find(&[profile.path().to_owned()]).unwrap();

        assert!(found.usable.is_empty(), "{:?}", found.usable);
    }

    #[test]
    #[cfg(unix)]
    fn follows_symlinks_into_intermediate_folders() {
        let build = fixture::build();
        let profile = profile_with_build_in_deps(&build);
        std::os::unix::fs::symlink("deps", profile.path().join("app")).unwrap();

        let found = find(&[profile.path().to_owned()]).unwrap();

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

    #[test]
    fn leaves_out_a_skipped_object_with_the_debug_id_of_a_usable_object() {
        let debug_id = "1c877035-9424-3a67-aa37-a2c7360781ed";
        let binary = DebugObject {
            has_debug_info: false,
            ..fixture::object("app", debug_id)
        };
        let dsym = fixture::object("app.dSYM", debug_id);

        let (_, skipped) = split_by_debug_id(vec![binary, dsym]);

        assert!(skipped.is_empty(), "{skipped:?}");
    }
}
