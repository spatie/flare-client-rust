//! Reads what Flare needs from one object file, like its debug ID.
//!
//! An object file is an executable, a library or a debug companion file such
//! as a `.dSYM` bundle, a `.debug` file or a `.pdb` file. One file can hold
//! more than one object: a universal macOS binary holds one per architecture.

use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::Context;
use debugid::{CodeId, DebugId};
use symbolic_common::ByteView;
use symbolic_debuginfo::{Archive, FileFormat, ObjectKind, peek};

/// The number of bytes that `peek` needs to recognize every format, including
/// the header of a universal macOS binary.
const PEEK_SIZE: u64 = 4096;

/// One object in a debug file, with the facts that Flare uses to match it to a
/// report.
///
/// Most files hold one object. A universal macOS binary holds one object per
/// architecture, so it gives more than one `DebugObject` with the same `path`.
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is a separate fact about the object, not a mode"
)]
pub(crate) struct DebugObject {
    /// The path of the file that holds this object.
    pub(crate) path: PathBuf,
    pub(crate) format: FileFormat,
    pub(crate) kind: ObjectKind,
    pub(crate) arch: &'static str,
    /// The ID that links a running binary to this object. The SDK sends the
    /// same ID with each report.
    pub(crate) debug_id: DebugId,
    /// The GNU build ID on Linux, the `LC_UUID` on macOS, or the timestamp and
    /// size of a Windows binary.
    pub(crate) code_id: Option<CodeId>,
    pub(crate) has_symbols: bool,
    pub(crate) has_debug_info: bool,
    pub(crate) has_unwind_info: bool,
    pub(crate) has_sources: bool,
}

/// The reason why Flare cannot use a debug object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Missing {
    DebugId,
    BuildId,
    DebugInfo,
}

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::DebugId => "the file has no debug ID",
            Self::BuildId => {
                "the file has no GNU build ID, so Flare cannot match it to the binary. \
                 Build with RUSTFLAGS=\"-C link-arg=-Wl,--build-id\""
            }
            Self::DebugInfo => "the file has no debug information",
        })
    }
}

impl DebugObject {
    /// Returns why Flare cannot use this object, or `None` when it can.
    pub(crate) fn missing(&self) -> Option<Missing> {
        if self.debug_id.is_nil() {
            Some(Missing::DebugId)
        } else if self.format == FileFormat::Elf && self.code_id.is_none() {
            // Without a build ID, `symbolic` makes the debug ID from the code in
            // `.text`. A `.debug` file made by `objcopy` has no code, so its ID
            // differs from the ID of the binary.
            Some(Missing::BuildId)
        } else if self.has_debug_info {
            None
        } else {
            Some(Missing::DebugInfo)
        }
    }
}

/// Reads the objects in the file at `path`.
///
/// Returns an empty list when the file is not an object file, or when it holds
/// only object kinds that Flare does not need, like the `.o` files of a build.
///
/// The file is memory mapped and not read into memory, because a debug file can
/// be hundreds of MB. The operating system then loads only the parts that the
/// parser reads. Another program must not change the file during the read,
/// because a file that becomes shorter can crash the tool.
pub(crate) fn read(path: &Path) -> anyhow::Result<Vec<DebugObject>> {
    if !looks_like_an_object(path)? {
        return Ok(Vec::new());
    }

    let data = ByteView::open(path).with_context(|| format!("cannot read {}", path.display()))?;
    let archive =
        Archive::parse(&data).with_context(|| format!("cannot parse {}", path.display()))?;

    let mut debug_objects = Vec::new();
    for object in archive.objects() {
        let object = object.with_context(|| format!("cannot parse {}", path.display()))?;

        if !matches!(
            object.kind(),
            ObjectKind::Executable | ObjectKind::Library | ObjectKind::Debug
        ) {
            continue;
        }

        debug_objects.push(DebugObject {
            path: path.to_owned(),
            format: object.file_format(),
            kind: object.kind(),
            arch: object.arch().name(),
            debug_id: object.debug_id(),
            code_id: object.code_id(),
            has_symbols: object.has_symbols(),
            has_debug_info: object.has_debug_info(),
            has_unwind_info: object.has_unwind_info(),
            has_sources: object.has_sources(),
        });
    }

    Ok(debug_objects)
}

/// Reads the start of the file to check its format, so a walk through a large
/// `target` folder does not read every file in full.
fn looks_like_an_object(path: &Path) -> anyhow::Result<bool> {
    let mut start = Vec::new();
    File::open(path)
        .and_then(|file| file.take(PEEK_SIZE).read_to_end(&mut start))
        .with_context(|| format!("cannot read {}", path.display()))?;

    Ok(peek(&start, true) != FileFormat::Unknown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture;

    #[test]
    fn reads_the_debug_file_of_a_build() {
        let build = fixture::build();

        let objects = read(&build.debug_file).unwrap();

        assert_eq!(objects.len(), 1);
        let object = objects.first().unwrap();
        assert!(!object.debug_id.is_nil());
        assert!(object.has_debug_info);
        assert_eq!(object.missing(), None);
    }

    #[test]
    fn ignores_files_that_are_not_object_files() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("main.d");
        std::fs::write(&path, "main: src/main.rs\n").unwrap();

        assert!(read(&path).unwrap().is_empty());
    }

    #[test]
    fn the_binary_and_its_debug_file_have_the_same_debug_id() {
        let build = fixture::build();

        let binary = read(&build.binary).unwrap();
        let debug_file = read(&build.debug_file).unwrap();

        assert_eq!(
            binary.first().unwrap().debug_id,
            debug_file.first().unwrap().debug_id
        );
    }

    /// The debug ID links a report to its debug file, so the SDK and this tool must
    /// read the same ID from the same binary. This test binary is that binary.
    #[test]
    fn the_sdk_and_this_tool_read_the_same_debug_id() {
        let address = the_sdk_and_this_tool_read_the_same_debug_id as fn() as usize;

        let objects = read(&std::env::current_exe().unwrap()).unwrap();
        let object = objects.first().unwrap();
        let images = flareapp_backtrace::debug_images(&[address]);

        // A Linux linker can leave out the build ID. The SDK then skips the binary,
        // and `upload-debug-files` refuses it.
        if object.code_id.is_none() {
            assert_eq!(images, Vec::new());
            return;
        }

        assert_eq!(
            images.first().unwrap().debug_id,
            object.debug_id.to_string()
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn refuses_elf_files_without_a_build_id() {
        let build = fixture::build_with(&["-C", "link-arg=-Wl,--build-id=none"]);

        let objects = read(&build.binary).unwrap();

        assert_eq!(objects.first().unwrap().missing(), Some(Missing::BuildId));
    }
}
