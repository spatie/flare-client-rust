//! Resolves a native stack trace. [`capture`](crate::capture) records only the raw
//! addresses on the app thread. The worker thread later finds the function, file
//! and line of each address.

use std::borrow::Cow;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};

use backtrace::BacktraceSymbol;

use flareapp_core::{Frame, ResolveFrames, StackTrace};

use crate::debug_images::debug_images;
use crate::frames::{
    FrameBuilder, StackFunction, UNKNOWN, is_same_place, with_location_on_top, without_type_prefix,
};

/// Function name prefixes of standard library frames that start a panic and call
/// the panic hook. These frames always sit right on top of the code that panicked.
///
/// `std::panicking::catch_unwind` is not in this list, because that frame sits
/// below the application code.
const PANIC_START_PREFIXES: &[&str] = &[
    "core::panicking::",
    "std::panicking::begin_panic",
    "std::panicking::panic_handler",
    "std::panicking::panic_with_hook",
    "std::panicking::rust_panic_with_hook",
    "std::panic::panic_any",
    "std::sys::backtrace::__rust_end_short_backtrace",
    "rust_begin_unwind",
    "__rustc::rust_begin_unwind",
];

/// Whether the `backtrace` crate panicked while the worker thread resolved a stack
/// trace.
///
/// The `backtrace` crate holds a global lock while the crate captures or resolves
/// a stack trace. A panic at that moment poisons the lock. After the panic, each
/// capture and each resolve of the `backtrace` crate panics, also on the app
/// threads. A panic in a panic hook stops the process. So after the first panic,
/// the Flare client no longer calls the `backtrace` crate.
static BACKTRACE_PANICKED: AtomicBool = AtomicBool::new(false);

/// Returns `true` after the `backtrace` crate panicked. See
/// [`BACKTRACE_PANICKED`].
pub(crate) fn backtrace_panicked() -> bool {
    BACKTRACE_PANICKED.load(Ordering::Relaxed)
}

/// A captured stack trace that is not resolved yet.
#[derive(Debug)]
pub struct Backtrace {
    pub(crate) inner: backtrace::Backtrace,
    pub(crate) frame_builder: FrameBuilder,
    /// Whether the stack trace was captured in a panic hook. See
    /// [`capture_panic`](crate::capture_panic).
    pub(crate) in_panic_hook: bool,
}

impl ResolveFrames for Backtrace {
    fn resolve(mut self: Box<Self>, location: &Frame) -> StackTrace {
        resolve_symbols(&mut self.inner);

        let mut functions = stack_functions(&self.inner);
        if self.in_panic_hook {
            functions.drain(..panic_start(&functions));
        }

        let mut frames = self.frame_builder.frames(functions);
        if self.in_panic_hook {
            remove_frames_above(&mut frames, location);
        }

        StackTrace {
            debug_images: debug_images(&instruction_addresses(&frames)),
            frames: with_location_on_top(frames, self.frame_builder.location_frame(location)),
        }
    }
}

/// Finds the function, file and line of each address of `backtrace`.
///
/// After a panic in the `backtrace` crate, this function leaves the addresses
/// unresolved. See [`BACKTRACE_PANICKED`]. Flare can still resolve the addresses
/// with an uploaded debug file.
fn resolve_symbols(backtrace: &mut backtrace::Backtrace) {
    if backtrace_panicked() {
        return;
    }

    if let Err(panic) = panic::catch_unwind(AssertUnwindSafe(|| backtrace.resolve())) {
        BACKTRACE_PANICKED.store(true, Ordering::Relaxed);
        // The worker thread catches the panic again, and logs the panic.
        panic::resume_unwind(panic);
    }
}

/// Returns the functions on the stack, innermost first.
fn stack_functions(backtrace: &backtrace::Backtrace) -> Vec<StackFunction<'_>> {
    backtrace
        .frames()
        .iter()
        // The stack can end with an empty address. No code lives there.
        .filter(|frame| !frame.ip().is_null())
        .flat_map(|frame| functions_at(frame.ip() as usize, frame.symbols()))
        .collect()
}

/// Removes the frames above the panic location, when the stack has a frame for
/// that place. Helpers like `Option::unwrap` sit between the panic machinery and
/// the line that called them, which is the panic location.
fn remove_frames_above(frames: &mut Vec<Frame>, location: &Frame) {
    if let Some(index) = frames
        .iter()
        .position(|frame| is_same_place(frame, location))
    {
        frames.drain(..index);
    }
}

/// Returns the addresses that the frames send to Flare.
fn instruction_addresses(frames: &[Frame]) -> Vec<usize> {
    frames
        .iter()
        .filter_map(|frame| frame.instruction_addr)
        .collect()
}

/// Returns the functions at one address of the stack, innermost first.
///
/// An address without symbols still gets a function, because Flare can resolve it.
/// On Linux, almost no address of a stripped binary has a symbol.
///
/// When the compiler inlined several functions at one address, the frames of
/// these functions get no address. Flare replaces a frame that has an address with
/// all the functions at that address. With an address on each of these frames,
/// every inlined function shows up several times.
fn functions_at(address: usize, symbols: &[BacktraceSymbol]) -> Vec<StackFunction<'_>> {
    match symbols {
        [] => vec![StackFunction {
            name: Cow::Borrowed(UNKNOWN),
            file: None,
            line: None,
            column: None,
            address: Some(address),
        }],
        [symbol] => vec![function_from(symbol, Some(address))],
        symbols => symbols
            .iter()
            .map(|symbol| function_from(symbol, None))
            .collect(),
    }
}

/// Returns the function of one symbol, with the address to send to Flare.
fn function_from(symbol: &BacktraceSymbol, address: Option<usize>) -> StackFunction<'_> {
    StackFunction {
        // `{:#}` leaves out the hash at the end of a Rust name, like `::h1a2b3c4d`.
        name: symbol.name().map_or(Cow::Borrowed(UNKNOWN), |name| {
            Cow::Owned(format!("{name:#}"))
        }),
        file: symbol.filename(),
        line: symbol.lineno(),
        column: symbol.colno(),
        address,
    }
}

/// Returns the index of the first function below the panic machinery: the code that
/// panicked. Returns `0` when the stack has no function of the panic machinery,
/// like the stack of a stripped binary without names.
fn panic_start(functions: &[StackFunction<'_>]) -> usize {
    functions
        .iter()
        .rposition(|function| starts_panic(&function.name))
        .map_or(0, |index| index + 1)
}

/// Returns whether a function is part of the standard library code that starts a
/// panic.
fn starts_panic(name: &str) -> bool {
    let path = without_type_prefix(name);

    PANIC_START_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::located_frame;

    fn function(name: &str) -> StackFunction<'_> {
        StackFunction {
            name: Cow::Borrowed(name),
            file: None,
            line: None,
            column: None,
            address: None,
        }
    }

    /// The stack of a panic in `my_app::checkout`, with a panic hook of the app that
    /// wraps the Flare hook.
    #[test]
    fn panics_start_below_the_panic_machinery() {
        let functions = [
            "flareapp_panic::install::{closure#0}",
            "<alloc::boxed::Box<dyn core::ops::function::Fn<(&std::panic::PanicHookInfo,)>> as core::ops::function::Fn<(&std::panic::PanicHookInfo,)>>::call",
            "my_app::telemetry::install::{closure#0}",
            "std::panicking::panic_with_hook",
            "std::panicking::panic_handler::{closure#0}",
            "std::sys::backtrace::__rust_end_short_backtrace::<std::panicking::panic_handler::{closure#0}, !>",
            "__rustc::rust_begin_unwind",
            "core::panicking::panic_fmt",
            "my_app::checkout",
            "std::panicking::catch_unwind::do_call::<my_app::main::{closure#0}>",
        ]
        .map(function);

        assert_eq!(functions[panic_start(&functions)].name, "my_app::checkout");
    }

    #[test]
    fn panics_of_panic_any_start_below_it() {
        let functions = [
            "std::panicking::begin_panic::<u8>",
            "std::panic::panic_any::<u8>",
            "my_app::checkout",
        ]
        .map(function);

        assert_eq!(panic_start(&functions), 2);
    }

    #[test]
    fn stacks_without_panic_machinery_start_at_the_top() {
        let functions = ["<unknown>", "<unknown>"].map(function);

        assert_eq!(panic_start(&functions), 0);
    }

    #[test]
    fn an_address_without_symbols_keeps_a_frame_with_its_address() {
        let functions = functions_at(0x1000, &[]);

        assert_eq!(functions.len(), 1);
        assert_eq!(functions[0].name, UNKNOWN);
        assert_eq!(functions[0].address, Some(0x1000));
    }

    #[test]
    fn only_addresses_with_one_function_are_sent() {
        let mut trace = backtrace::Backtrace::new_unresolved();
        trace.resolve();

        let sent = trace
            .frames()
            .iter()
            .flat_map(|frame| functions_at(frame.ip() as usize, frame.symbols()))
            .filter(|function| function.address.is_some())
            .count();
        let without_inlining = trace
            .frames()
            .iter()
            .filter(|frame| frame.symbols().len() <= 1)
            .count();

        assert_eq!(sent, without_inlining);
    }

    #[test]
    fn resolves_a_real_stack_trace() {
        let backtrace = Box::new(Backtrace {
            inner: backtrace::Backtrace::new_unresolved(),
            frame_builder: FrameBuilder::new(&["flareapp_backtrace".to_owned()]),
            in_panic_hook: false,
        });

        let frames = backtrace.resolve(&located_frame("src/lib.rs", 1)).frames;

        // This test lives in an internal crate, so its own frames are removed too.
        let internal: Vec<&str> = frames
            .iter()
            .filter_map(|frame| frame.class.as_deref())
            .filter(|class| {
                class.starts_with("backtrace::") || class.starts_with("flareapp_backtrace::")
            })
            .collect();
        assert!(frames.len() > 1, "{frames:#?}");
        assert_eq!(internal, Vec::<&str>::new());
    }
}
