//! Lists the loaded binaries and libraries that hold the addresses of a stack trace.
//! Flare uses this list to find the uploaded debug file for each address.

use std::ffi::OsStr;

use debugid::DebugId;
use findshlibs::{SharedLibrary, SharedLibraryId, TargetSharedLibrary};
use uuid::Uuid;

use flareapp_core::DebugImage;

/// Returns the loaded binaries and libraries that hold one of `addresses`.
///
/// A binary without a debug ID is left out, because Flare cannot link it to a debug
/// file. On Linux, that is a binary that was built without a GNU build ID.
///
/// This function is public only for a test of `cargo-flareapp`. That test makes sure
/// that the Flare client and the CLI read the same debug ID from a binary.
#[doc(hidden)]
pub fn debug_images(addresses: &[usize]) -> Vec<DebugImage> {
    let mut images = Vec::new();

    TargetSharedLibrary::each(|library| {
        let (start, size) = image_range(
            library.actual_load_addr().0,
            library.virtual_memory_bias().0,
            library.len(),
            cfg!(windows),
        );

        // An address before `start` wraps around to a huge number, so it does not match.
        if !addresses
            .iter()
            .any(|address| address.wrapping_sub(start) < size)
        {
            return;
        }

        if let Some(debug_id) = library.debug_id().as_ref().and_then(to_debug_id) {
            images.push(DebugImage {
                debug_id: debug_id.to_string(),
                image_addr: start,
                image_size: size,
                code_file: code_file(library.name()),
            });
        }
    });

    images
}

/// Returns the start address and the size of a loaded binary, as Flare needs them.
///
/// Flare looks up the function name and the source line of each stack frame in the
/// debug file of the binary. For this lookup, Flare subtracts the start address of
/// the binary from the instruction address of the frame. On Windows, the start
/// address must be the module base. The module base is the address of the first
/// byte of the binary in memory. The `findshlibs` crate gives the module base as
/// `bias`.
///
/// On Windows, `findshlibs` gives the address of the first code section as
/// `load_addr`. That address is usually 4 KiB above the module base. So this
/// function moves the start of the binary down to `bias`. The size grows by the
/// same amount, so the binary ends at the same address.
///
/// On Windows, a binary without a code section has the load address `usize::MAX`
/// and the size 0. So the binary matches no address, and this function returns
/// these values unchanged.
///
/// On other platforms, `load_addr` is already the start address that Flare needs.
/// This function returns `load_addr` and `size` unchanged.
fn image_range(load_addr: usize, bias: usize, size: usize, windows: bool) -> (usize, usize) {
    if !windows || size == 0 {
        return (load_addr, size);
    }

    (bias, size.saturating_add(load_addr.saturating_sub(bias)))
}

/// Returns the path of a loaded binary, or `None` when the path is empty.
fn code_file(name: &OsStr) -> Option<String> {
    (!name.is_empty()).then(|| name.to_string_lossy().into_owned())
}

/// Turns the ID of a loaded binary into the debug ID of its debug file. This must
/// give the same result as `symbolic`, which reads the ID from the debug file.
fn to_debug_id(id: &SharedLibraryId) -> Option<DebugId> {
    let debug_id = match id {
        SharedLibraryId::Uuid(bytes) => DebugId::from_uuid(Uuid::from_bytes(*bytes)),
        SharedLibraryId::GnuBuildId(build_id) => {
            // A build ID can have any length. A debug ID uses the first 16 bytes.
            let mut guid = [0; 16];
            for (byte, build_id_byte) in guid.iter_mut().zip(build_id) {
                *byte = *build_id_byte;
            }
            DebugId::from_guid_age(&guid, 0).ok()?
        }
        SharedLibraryId::PdbSignature(guid, age) => DebugId::from_guid_age(guid, *age).ok()?,
        SharedLibraryId::PeSignature(..) => return None,
    };

    (!debug_id.is_nil()).then_some(debug_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mach_o_uuid_is_the_debug_id() {
        let id = SharedLibraryId::Uuid([
            0xf1, 0x2a, 0x7d, 0xb2, 0x03, 0xd7, 0x37, 0x0d, 0xa8, 0x20, 0x10, 0x74, 0x02, 0xc0,
            0xc6, 0xe7,
        ]);

        assert_eq!(
            to_debug_id(&id).unwrap().to_string(),
            "f12a7db2-03d7-370d-a820-107402c0c6e7"
        );
    }

    #[test]
    fn a_build_id_is_read_as_a_little_endian_guid() {
        let id = SharedLibraryId::GnuBuildId(vec![
            0xa3, 0x73, 0xa9, 0x87, 0xe7, 0x84, 0x8e, 0x83, 0x32, 0x60, 0x43, 0x23, 0x28, 0x99,
            0x5b, 0x69, 0xf9, 0x60, 0x38, 0x1d,
        ]);

        assert_eq!(
            to_debug_id(&id).unwrap().to_string(),
            "87a973a3-84e7-838e-3260-432328995b69"
        );
    }

    #[test]
    fn a_short_build_id_is_filled_with_zeros() {
        let id = SharedLibraryId::GnuBuildId(vec![0xa3, 0x73, 0xa9, 0x87]);

        assert_eq!(
            to_debug_id(&id).unwrap().to_string(),
            "87a973a3-0000-0000-0000-000000000000"
        );
    }

    #[test]
    fn a_pdb_signature_keeps_its_age() {
        let guid = [
            0xa3, 0x73, 0xa9, 0x87, 0xe7, 0x84, 0x8e, 0x83, 0x32, 0x60, 0x43, 0x23, 0x28, 0x99,
            0x5b, 0x69,
        ];

        assert_eq!(
            to_debug_id(&SharedLibraryId::PdbSignature(guid, 10))
                .unwrap()
                .to_string(),
            "87a973a3-84e7-838e-3260-432328995b69-a"
        );
    }

    #[test]
    fn a_pe_signature_has_no_debug_id() {
        assert_eq!(to_debug_id(&SharedLibraryId::PeSignature(1, 2)), None);
    }

    #[test]
    fn an_empty_build_id_has_no_debug_id() {
        assert_eq!(to_debug_id(&SharedLibraryId::GnuBuildId(Vec::new())), None);
    }

    #[test]
    fn a_binary_without_a_path_has_no_code_file() {
        assert_eq!(code_file(OsStr::new("")), None);
    }

    #[test]
    fn a_binary_with_a_path_has_that_path_as_code_file() {
        assert_eq!(
            code_file(OsStr::new("/usr/lib/libc.so.6")).as_deref(),
            Some("/usr/lib/libc.so.6")
        );
    }

    #[test]
    fn outside_windows_the_load_address_is_the_image_start() {
        assert_eq!(
            image_range(0x7ff6_0000_1000, 0x7ff6_0000_0000, 0x5000, false),
            (0x7ff6_0000_1000, 0x5000)
        );
    }

    #[test]
    fn on_windows_the_module_base_is_the_image_start() {
        assert_eq!(
            image_range(0x7ff6_0000_1000, 0x7ff6_0000_0000, 0x5000, true),
            (0x7ff6_0000_0000, 0x6000)
        );
    }

    #[test]
    fn on_windows_the_image_ends_at_the_same_address() {
        let (start, size) = image_range(0x7ff6_0000_1000, 0x7ff6_0000_0000, 0x5000, true);

        assert_eq!(start + size, 0x7ff6_0000_1000 + 0x5000);
    }

    #[test]
    fn on_windows_a_module_without_code_matches_no_address() {
        assert_eq!(
            image_range(usize::MAX, 0x7ff6_0000_0000, 0, true),
            (usize::MAX, 0)
        );
    }

    #[test]
    fn no_addresses_need_no_debug_images() {
        assert_eq!(debug_images(&[]), Vec::new());
    }
}
