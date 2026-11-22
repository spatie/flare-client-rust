//! Panic reports for a panic whose payload is not text, like a panic from
//! `std::panic::panic_any`.
//!
//! This test has its own test binary, because the panic hook is global.

use std::panic;
use std::thread;
use std::time::Duration;

use flareapp_core::test_support;

#[test]
fn panics_without_a_text_payload_get_a_placeholder_message() {
    let transport = test_support::run(
        |config| config.shutdown_timeout(Duration::from_secs(5)),
        || {
            flareapp_panic::install();
            let result = thread::spawn(|| panic::panic_any(42)).join();
            assert!(result.is_err());
        },
    );

    let report = &transport.bodies("/v1/errors")[0];
    assert_eq!(report["message"], "Box<dyn Any>");
}
