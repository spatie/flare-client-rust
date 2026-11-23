//! Checks that a panic inside the `backtrace` crate does not make later captures
//! panic.
//!
//! The `backtrace` crate holds a global lock while it captures or resolves a stack
//! trace. A panic at that moment poisons the lock for the rest of the process. So
//! this test has its own file, and with that its own process.

use std::panic::{self, AssertUnwindSafe, Location};
use std::thread;

use flareapp_core::test_support::DiscardTransport;
use flareapp_core::{Config, Frame, ResolveFrames};

/// Makes the `backtrace` crate panic while the crate holds its global lock, like
/// a panic on broken debug info.
fn poison_the_lock() {
    let address = backtrace::Backtrace::new_unresolved().frames()[0].ip();
    let result = panic::catch_unwind(|| {
        backtrace::resolve(address, |_| panic!("broken debug info"));
    });

    assert!(result.is_err());
}

#[test]
fn captures_after_a_panic_in_the_backtrace_crate_do_not_panic() {
    let _flare = flareapp_core::init(Config::new().api_key("secret").transport(DiscardTransport));
    let client = flareapp_core::current().unwrap();
    let earlier = flareapp_backtrace::capture(&client);
    let location = Frame::from_location(Location::caller());

    poison_the_lock();

    // Each step runs on a new thread, because the `backtrace` crate panics on the
    // poisoned lock only once on each thread.
    let poisoned = thread::spawn(backtrace::Backtrace::new_unresolved).join();
    assert!(
        poisoned.is_err(),
        "the lock of the backtrace crate is not poisoned"
    );

    let resolve_earlier =
        move || panic::catch_unwind(AssertUnwindSafe(|| Box::new(earlier).resolve(&location)));
    thread::spawn(resolve_earlier).join().unwrap().ok();

    let later = thread::spawn(move || {
        let backtrace = flareapp_backtrace::capture(&client);

        Box::new(backtrace).resolve(&Frame::from_location(Location::caller()))
    })
    .join();
    let stack_trace = later.expect("a capture after the panic panicked");
    assert_eq!(stack_trace.frames.len(), 1);
}
