//! Helpers for the tests of this crate.

use flareapp_core::Frame;

use crate::frames::FrameBuilder;

/// Returns a frame builder that marks no crate as application code.
pub(crate) fn no_app_crates() -> FrameBuilder {
    FrameBuilder::new(&[])
}

/// Returns a frame at `file` and `line_number`, marked as application code.
pub(crate) fn located_frame(file: &str, line_number: u32) -> Frame {
    Frame {
        file: file.to_owned(),
        line_number,
        column_number: None,
        method: None,
        class: None,
        is_application_frame: true,
        instruction_addr: None,
    }
}
