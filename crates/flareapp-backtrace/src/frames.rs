//! Turns the functions of a stack into Flare frames.
//!
//! The native and the text stack traces both use [`FrameBuilder`]. This module
//! also decides which frames are application code, and which frames on top of the
//! stack belong to the code that captured the stack trace.

use std::borrow::Cow;
use std::path::Path;

use flareapp_core::{Frame, file_crate_name, is_application_file, is_dependency, is_flare_crate};

/// The file or function of a frame when it is not known.
pub(crate) const UNKNOWN: &str = "<unknown>";

/// Function name prefixes of standard library frames that capture the stack trace
/// or run the panic machinery. These frames are removed from the top of the stack.
const INTERNAL_PREFIXES: &[&str] = &[
    "std::backtrace",
    "std::panicking::",
    "core::panicking::",
    "std::panic::",
    "std::sys::backtrace::",
    "rust_begin_unwind",
    "__rustc::",
];

/// The crates outside the Flare client that capture the stack trace or report
/// errors. See [`is_internal_crate`].
const INTERNAL_DEPENDENCIES: &[&str] = &["backtrace", "anyhow"];

/// One function on the stack.
pub(crate) struct StackFunction<'a> {
    pub(crate) name: Cow<'a, str>,
    pub(crate) file: Option<&'a Path>,
    pub(crate) line: Option<u32>,
    pub(crate) column: Option<u32>,
    /// The address to send to Flare. See `native::functions_at`.
    pub(crate) address: Option<usize>,
}

/// Turns function names and source locations into Flare frames, using the client's
/// settings to decide which frames are application code.
#[derive(Debug)]
pub(crate) struct FrameBuilder {
    app_crates: Vec<String>,
}

impl FrameBuilder {
    pub(crate) fn new(app_crates: &[String]) -> Self {
        Self {
            app_crates: app_crates.to_vec(),
        }
    }

    /// Turns the functions of a stack, innermost first, into Flare frames. The
    /// functions on top that captured the stack trace or made the report are left out.
    pub(crate) fn frames<'a, I>(&self, functions: I) -> Vec<Frame>
    where
        I: IntoIterator<Item = StackFunction<'a>>,
    {
        functions
            .into_iter()
            .skip_while(|function| is_internal(&function.name, function.file))
            .map(|function| self.frame(&function))
            .collect()
    }

    fn frame(&self, function: &StackFunction<'_>) -> Frame {
        let (class, method) = split_name(&function.name);
        let is_application_frame =
            is_application_frame(&function.name, function.file, &self.app_crates);

        Frame {
            file: function.file.map_or_else(
                || UNKNOWN.to_owned(),
                |file| file.to_string_lossy().into_owned(),
            ),
            line_number: function.line.unwrap_or(0),
            column_number: function.column,
            method: Some(method.to_owned()),
            class: class.map(str::to_owned),
            is_application_frame,
            instruction_addr: function.address,
        }
    }

    /// Marks the report location as application code, unless it is in a dependency
    /// or in the Flare client.
    pub(crate) fn location_frame(&self, location: &Frame) -> Frame {
        Frame {
            is_application_frame: is_application_file(Path::new(&location.file), &self.app_crates),
            ..location.clone()
        }
    }
}

/// Puts the frame of the report location on top of the stack trace, unless the
/// stack trace already has a frame for that place.
pub(crate) fn with_location_on_top(mut frames: Vec<Frame>, location: Frame) -> Vec<Frame> {
    if !frames.iter().any(|frame| is_same_place(frame, &location)) {
        frames.insert(0, location);
    }

    frames
}

/// Returns the addresses that the frames send to Flare.
pub(crate) fn instruction_addresses(frames: &[Frame]) -> Vec<usize> {
    frames
        .iter()
        .filter_map(|frame| frame.instruction_addr)
        .collect()
}

/// Returns whether `frame` points at the same file and line as the report
/// location. Frames from debug info have full paths. The report location has a
/// full path only when the workspace root is known, and a relative path like
/// `src/main.rs` without it. So only the end of the path must match.
pub(crate) fn is_same_place(frame: &Frame, location: &Frame) -> bool {
    frame.line_number == location.line_number && Path::new(&frame.file).ends_with(&location.file)
}

/// Returns whether a function belongs to the code that captured the stack trace
/// or made the report: the panic and backtrace code of the standard library, the
/// `backtrace` crate, `anyhow`, or a Flare crate. [`FrameBuilder::frames`] removes
/// these functions from the top of the stack.
fn is_internal(name: &str, file: Option<&Path>) -> bool {
    let path = without_type_prefix(name);

    INTERNAL_PREFIXES.iter().any(|prefix| path.starts_with(prefix))
        || is_internal_crate(crate_name(name))
        || file.is_some_and(is_internal_file)
        // The panic hook is called through `Box<dyn Fn>`.
        || (name.starts_with("<alloc::boxed::Box<") && name.contains("core::ops::function::Fn"))
        // anyhow's trait methods, like `<Result<T, E> as anyhow::Context<T, E>>::context`.
        || name.contains(" as anyhow::")
}

/// Splits a function name into the part before the last `::` and the function
/// itself. `::` inside `<…>` does not count, and generic arguments like
/// `create::<Order>` stay with the function.
fn split_name(name: &str) -> (Option<&str>, &str) {
    let mut depth = 0_i32;
    let mut previous = ' ';
    let mut separators = Vec::new();
    let mut characters = name.char_indices().peekable();

    while let Some((index, character)) = characters.next() {
        match character {
            '<' => depth += 1,
            // The `>` of `->` in a function type does not close a `<`.
            '>' if previous != '-' => depth -= 1,
            ':' if depth == 0 && characters.peek().is_some_and(|(_, next)| *next == ':') => {
                separators.push(index);
                characters.next();
            }
            _ => {}
        }
        previous = character;
    }

    // In `create::<Order>`, the last `::` belongs to the generic arguments.
    if let Some(&last) = separators.last()
        && name
            .get(last + 2..)
            .is_some_and(|rest| rest.starts_with('<'))
    {
        separators.pop();
    }

    match separators.last() {
        Some(&index) => (name.get(..index), name.get(index + 2..).unwrap_or_default()),
        None => (None, name),
    }
}

/// Returns whether `file` belongs to a dependency that [`is_internal_crate`]
/// accepts, like the `backtrace` crate or a Flare crate. Builds with
/// `debug = "line-tables-only"` need this check, because their function names
/// have no module path.
fn is_internal_file(file: &Path) -> bool {
    is_dependency(file) && file_crate_name(file).is_some_and(|name| is_internal_crate(&name))
}

/// Returns whether a crate captures the stack trace or reports errors: a crate of
/// the Flare client, `backtrace` or `anyhow`. The frames of these crates are
/// removed from the top of the stack, also when their function names have no
/// module path.
///
/// The name must match exactly, so an app crate like `flareapp_demo` stays.
fn is_internal_crate(name: &str) -> bool {
    is_flare_crate(name) || INTERNAL_DEPENDENCIES.contains(&name)
}

/// Returns the crate a function belongs to: the first part of its name.
fn crate_name(name: &str) -> &str {
    let name = without_type_prefix(name);

    name.split("::").next().unwrap_or(name)
}

/// Returns the function name without the `<` and `&` characters at its start.
/// Methods have names like `<backtrace::Backtrace>::create` or
/// `<&&flareapp::main_error::MainError<E> as …>::report`.
pub(crate) fn without_type_prefix(name: &str) -> &str {
    name.trim_start_matches(['<', '&'])
}

/// Returns whether a frame is application code. The file decides first. Code in
/// the standard library, in a dependency or in the Flare client is not application
/// code, also when that code runs a trait method for a type of the app. Only a
/// dependency that the app marked with `Config::app_crate` is application code.
/// Without a file, the crate name decides.
fn is_application_frame(name: &str, file: Option<&Path>, app_crates: &[String]) -> bool {
    if let Some(file) = file {
        return is_application_file(file, app_crates);
    }

    app_crates
        .iter()
        .any(|app_crate| app_crate == crate_name(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{located_frame, no_app_crates};

    #[test]
    fn splits_names_at_the_last_separator() {
        assert_eq!(
            split_name("my_app::orders::OrderService::create"),
            (Some("my_app::orders::OrderService"), "create")
        );
        assert_eq!(split_name("main"), (None, "main"));
        assert_eq!(
            split_name("my_app::main::{{closure}}"),
            (Some("my_app::main"), "{{closure}}")
        );
    }

    #[test]
    fn ignores_separators_inside_generics() {
        assert_eq!(
            split_name("<my_app::Order as core::fmt::Display>::fmt"),
            (Some("<my_app::Order as core::fmt::Display>"), "fmt")
        );
        assert_eq!(
            split_name("my_app::Cache<std::string::String>::get"),
            (Some("my_app::Cache<std::string::String>"), "get")
        );
    }

    #[test]
    fn keeps_generic_arguments_with_the_function() {
        assert_eq!(
            split_name("flareapp::report_error_with::<my_app::OrderFailed>"),
            (Some("flareapp"), "report_error_with::<my_app::OrderFailed>")
        );
        assert_eq!(
            split_name("<core::option::Option<u32>>::unwrap_or_else::<my_app::main::{closure#0}>"),
            (
                Some("<core::option::Option<u32>>"),
                "unwrap_or_else::<my_app::main::{closure#0}>"
            )
        );
    }

    #[test]
    fn ignores_arrows_in_function_types() {
        assert_eq!(
            split_name("my_app::run<fn() -> u8>::call"),
            (Some("my_app::run<fn() -> u8>"), "call")
        );
    }

    #[test]
    fn finds_the_crate_of_a_function() {
        assert_eq!(crate_name("my_app::orders::create"), "my_app");
        assert_eq!(
            crate_name("<my_app::Order as core::fmt::Display>::fmt"),
            "my_app"
        );
        assert_eq!(crate_name("main"), "main");
    }

    #[test]
    fn frames_of_the_backtrace_crate_are_internal() {
        assert!(is_internal("backtrace::backtrace::trace", None));
        assert!(is_internal(
            "<backtrace::capture::Backtrace>::new_unresolved",
            None
        ));
    }

    #[test]
    fn frames_of_the_panic_machinery_are_internal() {
        assert!(is_internal("std::panicking::begin_panic_handler", None));
    }

    #[test]
    fn frames_of_flare_crates_are_internal() {
        assert!(is_internal("flareapp::report_error_with", None));
        assert!(is_internal(
            "flareapp_anyhow::report_with::<flareapp_anyhow::report::{closure#0}>",
            None
        ));
    }

    #[test]
    fn frames_of_flare_crates_that_capture_no_stack_trace_are_internal() {
        assert!(is_internal("flareapp_tracing::FlareLayer::on_event", None));
    }

    #[test]
    fn the_panic_hook_call_through_a_box_is_internal() {
        assert!(is_internal(
            "<alloc::boxed::Box<F,A> as core::ops::function::Fn<Args>>::call",
            None
        ));
    }

    #[test]
    fn reporting_the_error_of_main_is_internal() {
        assert!(is_internal(
            "<&&flareapp::main_error::MainError<my_app::Failed> as \
             flareapp::main_error::ReportMainError>::report",
            None
        ));
    }

    #[test]
    fn app_frames_are_not_internal() {
        assert!(!is_internal("my_app::main", None));
    }

    #[test]
    fn frames_of_internal_crates_are_internal_without_a_module_path() {
        let registry = "/usr/local/cargo/registry/src/index.crates.io-1949cf8c6b5b557f";
        let backtrace = format!("{registry}/backtrace-0.3.77/src/backtrace/libunwind.rs");
        let flareapp = format!("{registry}/flareapp-backtrace-0.1.0/src/lib.rs");

        assert!(is_internal("trace", Some(Path::new(&backtrace))));
        assert!(is_internal("capture", Some(Path::new(&flareapp))));
    }

    #[cfg(windows)]
    #[test]
    fn frames_of_internal_crates_on_windows_are_internal() {
        let flareapp = r"C:\Users\me\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f\flareapp-backtrace-0.1.0\src\lib.rs";

        assert!(is_internal("capture", Some(Path::new(flareapp))));
    }

    #[test]
    fn frames_of_other_dependencies_are_not_internal() {
        let tokio = "/usr/local/cargo/registry/src/index.crates.io-1949cf8c6b5b557f/tokio-1.54.1/src/runtime/park.rs";

        assert!(!is_internal("block_on", Some(Path::new(tokio))));
    }

    #[test]
    fn frames_of_app_files_are_not_internal() {
        assert!(!is_internal("main", Some(Path::new("/app/src/main.rs"))));
    }

    #[test]
    fn app_crates_with_an_internal_name_are_not_internal() {
        let app = Path::new("/home/me/flareapp-demo/src/main.rs");

        assert!(!is_internal("main", Some(app)));
    }

    #[test]
    fn crates_that_only_start_like_an_internal_crate_are_not_internal() {
        let registry = "/usr/local/cargo/registry/src/index.crates.io-1949cf8c6b5b557f";
        let demo = format!("{registry}/flareapp-demo-0.1.0/src/lib.rs");

        assert!(!is_internal("flareapp_demo::main", None));
        assert!(!is_internal(
            "<flareapp_demo::Order as core::fmt::Display>::fmt",
            None
        ));
        assert!(!is_internal("main", Some(Path::new(&demo))));
    }

    #[test]
    fn app_crates_decide_when_the_file_is_unknown() {
        let app_crates = ["my_app".to_owned()];

        assert!(is_application_frame("my_app::main", None, &app_crates));
    }

    #[test]
    fn other_crates_are_not_application_code_when_the_file_is_unknown() {
        let app_crates = ["my_app".to_owned()];

        assert!(!is_application_frame("tokio::run", None, &app_crates));
    }

    #[test]
    fn dependency_code_for_app_types_is_not_application_code() {
        let app_crates = ["my_app".to_owned()];
        let axum = Path::new(
            "/home/me/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/axum-0.8.9/src/handler/mod.rs",
        );

        assert!(!is_application_frame(
            "<my_app::handler as axum::handler::Handler>::call",
            Some(axum),
            &app_crates
        ));
    }

    #[test]
    fn std_is_not_application_code() {
        let std = Path::new("/rustc/b940084d7/library/std/src/rt.rs");

        assert!(!is_application_frame("std::rt::lang_start", Some(std), &[]));
    }

    #[test]
    fn dependencies_are_not_application_code() {
        let registry = Path::new(
            "/home/me/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/tokio-1.54.1/src/lib.rs",
        );

        assert!(!is_application_frame("tokio::run", Some(registry), &[]));
    }

    #[test]
    fn dependencies_in_docker_images_are_not_application_code() {
        let registry = Path::new("/usr/local/cargo/registry/src/index/tokio-1.54.1/src/lib.rs");

        assert!(!is_application_frame("tokio::run", Some(registry), &[]));
    }

    #[test]
    fn dependencies_on_windows_are_not_application_code() {
        let tokio = Path::new(
            r"C:\Users\me\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f\tokio-1.54.1\src\runtime\park.rs",
        );
        let std = Path::new(r"/rustc/b940084d7\library\std\src\rt.rs");

        assert!(!is_application_frame("block_on", Some(tokio), &[]));
        assert!(!is_application_frame("lang_start", Some(std), &[]));
    }

    #[test]
    fn app_folders_named_like_cargo_folders_are_application_code() {
        for file in [
            "/app/crates/registry/src/lib.rs",
            "/srv/registry/src/main.rs",
            "/app/src/rustc/mod.rs",
        ] {
            assert!(
                is_application_frame("run", Some(Path::new(file)), &[]),
                "{file}"
            );
        }
    }

    #[test]
    fn git_and_rust_src_paths_are_not_application_code() {
        for file in [
            "/home/me/.cargo/git/checkouts/axum-2b8ad3d5d0c2e5f1/a1b2c3d/axum/src/lib.rs",
            "/home/me/.rustup/toolchains/stable/lib/rustlib/src/rust/library/std/src/rt.rs",
        ] {
            assert!(
                !is_application_frame("run", Some(Path::new(file)), &[]),
                "{file}"
            );
        }
    }

    #[test]
    fn dependencies_marked_as_app_crates_are_application_code() {
        let billing = Path::new(
            "/home/me/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/my-billing-1.2.0/src/lib.rs",
        );

        assert!(is_application_frame(
            "charge",
            Some(billing),
            &["my_billing".to_owned()]
        ));
    }

    #[test]
    fn dependencies_without_the_mark_are_not_application_code() {
        let billing = Path::new(
            "/home/me/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/my-billing-1.2.0/src/lib.rs",
        );

        assert!(!is_application_frame("charge", Some(billing), &[]));
    }

    #[test]
    fn other_files_are_application_code() {
        let app = Path::new("/app/src/main.rs");

        assert!(is_application_frame("other::run", Some(app), &[]));
    }

    #[test]
    fn frames_without_a_file_or_app_crate_are_not_application_code() {
        assert!(!is_application_frame("other::run", None, &[]));
    }

    #[test]
    fn flare_crates_in_a_path_dependency_are_not_application_code() {
        let tower = Path::new("/code/flare-client-rust/crates/flareapp-tower/src/lib.rs");

        assert!(!is_application_frame(
            "<flareapp_tower::RequestService<S> as tower_service::Service<R>>::call",
            Some(tower),
            &[]
        ));
    }

    #[test]
    fn a_report_location_in_a_flare_crate_is_not_application_code() {
        let location = located_frame("crates/flareapp-actix/src/lib.rs", 5);

        assert!(
            !no_app_crates()
                .location_frame(&location)
                .is_application_frame
        );
    }

    #[test]
    fn a_report_location_in_a_dependency_is_not_application_code() {
        let location = located_frame(
            "/cargo/registry/src/index.crates.io-1949cf8c6b5b557f/axum-0.8.9/src/lib.rs",
            5,
        );

        assert!(
            !no_app_crates()
                .location_frame(&location)
                .is_application_frame
        );
    }

    #[test]
    fn a_report_location_in_the_app_is_application_code() {
        let location = located_frame("/app/src/main.rs", 5);

        assert!(
            no_app_crates()
                .location_frame(&location)
                .is_application_frame
        );
    }

    #[test]
    fn puts_the_report_location_on_top_when_the_stack_trace_lost_it() {
        let frames = vec![located_frame("<unknown>", 0)];
        let location = located_frame("src/main.rs", 90);

        let frames = with_location_on_top(frames, location.clone());

        assert_eq!(frames, vec![location, located_frame("<unknown>", 0)]);
    }

    #[test]
    fn keeps_the_stack_trace_when_it_has_the_report_location() {
        let frames = vec![located_frame("/app/src/main.rs", 90)];

        let frames = with_location_on_top(frames, located_frame("src/main.rs", 90));

        assert_eq!(frames, vec![located_frame("/app/src/main.rs", 90)]);
    }
}
