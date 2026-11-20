//! Panic reports when the app wraps the Flare panic hook in a hook of its own, like
//! `color-eyre` and `human-panic` do.
//!
//! This is an integration test, so its crate is not an internal Flare crate and
//! its frames are kept.

#![expect(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "a panic is a clear failure in a test, and these tests panic on purpose"
)]

use std::panic;
use std::sync::Once;
use std::thread;
use std::time::Duration;

use serde_json::Value;

use flareapp_core::test_support;

/// Installs the Flare hook, and wraps it in a hook of this test crate.
fn install_wrapped_hook() {
    static INSTALLED: Once = Once::new();

    INSTALLED.call_once(|| {
        flareapp_panic::install();
        let flare_hook = panic::take_hook();
        panic::set_hook(Box::new(move |info| flare_hook(info)));
    });
}

/// Runs `work` on a new thread with the wrapped hook, and returns the stack trace
/// of the panic report.
fn stack_trace_of_panic(work: fn()) -> Vec<Value> {
    let transport = test_support::run(
        |config| config.shutdown_timeout(Duration::from_secs(5)),
        || {
            install_wrapped_hook();
            let result = thread::spawn(work).join();
            assert!(result.is_err());
        },
    );

    let report = &transport.bodies("/v1/errors")[0];

    report["stacktrace"].as_array().unwrap().clone()
}

#[inline(never)]
fn checkout() {
    panic!("payment failed");
}

#[inline(never)]
fn unwrap_missing_order() {
    let order: Option<u32> = std::hint::black_box(None);
    order.unwrap();
}

#[test]
fn panic_reports_start_at_the_code_that_panicked() {
    let frames = stack_trace_of_panic(checkout);

    assert_eq!(frames[0]["method"], "checkout", "{frames:#?}");
    assert_eq!(frames[0]["class"], "wrapped_hook");
}

#[test]
fn panic_reports_start_at_the_caller_of_unwrap() {
    let frames = stack_trace_of_panic(unwrap_missing_order);

    assert_eq!(frames[0]["method"], "unwrap_missing_order", "{frames:#?}");
}

/// `std::panicking::catch_unwind` runs the thread, below the code that panicked.
#[test]
fn panic_reports_keep_the_callers_of_the_code_that_panicked() {
    let frames = stack_trace_of_panic(checkout);

    assert!(
        frames
            .iter()
            .any(|frame| frame["class"] == "std::panicking::catch_unwind"),
        "{frames:#?}"
    );
}
