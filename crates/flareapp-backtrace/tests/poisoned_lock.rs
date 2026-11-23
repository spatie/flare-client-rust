//! Checks that a panic inside the `backtrace` crate does not make later captures
//! panic.
//!
//! The `backtrace` crate holds a global lock while the crate captures or resolves
//! a stack trace. A panic at that moment poisons the lock for the rest of the
//! process. So this test has its own file, and with that its own process.

use std::panic::{self, AssertUnwindSafe, Location};
use std::thread;

use flareapp_core::test_support::DiscardTransport;
use flareapp_core::{Config, Frame, ResolveFrames};

#[test]
fn captures_after_a_panic_in_the_backtrace_crate_do_not_panic() {
    let _flare = flareapp_core::init(Config::new().api_key("secret").transport(DiscardTransport));
    let client = flareapp_core::current().unwrap();
    let earlier = flareapp_backtrace::capture(&client);
    let location = Frame::from_location(Location::caller());

    // Make the `backtrace` crate panic while the crate holds its lock, like a panic
    // on broken debug info.
    let address = backtrace::Backtrace::new_unresolved().frames()[0].ip();
    let poisoning = panic::catch_unwind(|| {
        backtrace::resolve(address, |_| panic!("broken debug info"));
    });
    assert!(poisoning.is_err());

    // Each step runs on a new thread, because the `backtrace` crate panics on the
    // poisoned lock only once on each thread.
    let poisoned = thread::spawn(backtrace::Backtrace::new_unresolved).join();
    assert!(
        poisoned.is_err(),
        "the lock of the backtrace crate is not poisoned"
    );

    // The worker thread resolves a stack trace, and the `backtrace` crate panics.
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
