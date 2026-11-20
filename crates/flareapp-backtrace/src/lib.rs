//! Captures stack traces for Flare reports.
//!
//! [`capture`] only records the raw addresses of the stack, which takes
//! microseconds. [`from_std_backtrace`] reads a stack trace that Rust's standard
//! library captured, like the one in an `anyhow::Error`. The worker thread later
//! turns them into function names, files and lines, and decides which frames are
//! your code. Optimized builds can lose the frame of the place where the report
//! was made, like the body of an `async fn`, so the stack trace gets that frame
//! back on top when it is missing.
//!
//! [`capture`] also keeps the addresses and lists the binaries and libraries they
//! are in, so Flare can resolve them with an uploaded debug file. An app can then
//! ship a stripped binary.
//!
//! Without an uploaded debug file, release builds need debug info for files, lines
//! and full function names:
//!
//! ```toml
//! [profile.release]
//! debug = "limited"
//! ```
//!
//! Without it, frames still have function names. With `"line-tables-only"`,
//! frames have files and lines, but function names lose their module, like
//! `create` instead of `my_app::orders::OrderService::create`.

use std::env;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use backtrace::BacktraceSymbol;
use debugid::DebugId;
use findshlibs::{SharedLibrary, SharedLibraryId, TargetSharedLibrary};
use uuid::Uuid;

use flareapp_core::{Client, DebugImage, Frame, ResolveFrames, StackTrace};

/// The file or function of a frame when it isn't known.
const UNKNOWN: &str = "<unknown>";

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

/// Function name prefixes of standard library frames that start a panic and call
/// the panic hook. They always sit right on top of the code that panicked.
///
/// `std::panicking::catch_unwind` is not one of them: it sits below the app code.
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

/// Crates that capture the stack trace or report errors. Their frames are removed
/// from the top of the stack, also when their function names have no module path.
///
/// The names must match exactly, so an app crate like `flareapp_demo` stays.
const INTERNAL_CRATES: &[&str] = &[
    "backtrace",
    "anyhow",
    "flareapp",
    "flareapp_actix",
    "flareapp_core",
    "flareapp_backtrace",
    "flareapp_panic",
    "flareapp_anyhow",
];

/// A captured stack trace that isn't resolved yet.
#[derive(Debug)]
pub struct Backtrace {
    inner: backtrace::Backtrace,
    frames: FrameBuilder,
    /// Whether the stack trace was captured in a panic hook. See [`capture_panic`].
    in_panic_hook: bool,
}

/// A stack trace in the text format of Rust's standard library, read on the worker
/// thread.
#[derive(Debug)]
pub struct TextBacktrace {
    text: String,
    /// The working folder when the text was printed. The standard library prints
    /// paths inside it as relative paths, like `./src/main.rs`.
    current_dir: Option<PathBuf>,
    frames: FrameBuilder,
}

/// Turns function names and source locations into Flare frames, using the client's
/// settings to decide which frames are application code.
#[derive(Debug)]
struct FrameBuilder {
    app_crates: Vec<String>,
}

/// Captures the stack trace of the current thread.
///
/// Uses the client's settings to decide later which frames are application code.
pub fn capture(client: &Client) -> Backtrace {
    Backtrace {
        inner: backtrace::Backtrace::new_unresolved(),
        frames: FrameBuilder::new(client),
        in_panic_hook: false,
    }
}

/// Captures the stack trace of the current thread in a panic hook.
///
/// The stack trace starts at the code that panicked. Everything above it goes: the
/// panic machinery of the standard library, and the panic hooks. This includes the
/// hooks that wrap the Flare hook, like the ones of `color-eyre` or of the app
/// itself. Flare groups errors by their first application frame, so a hook on top
/// would put every panic in one group.
pub fn capture_panic(client: &Client) -> Backtrace {
    Backtrace {
        in_panic_hook: true,
        ..capture(client)
    }
}

/// Reads a stack trace that Rust's standard library printed, like
/// `std::backtrace::Backtrace::to_string()`. Lines that don't fit the format are
/// skipped.
///
/// Call it right after printing, on the same thread: relative paths in the text
/// are read from the working folder at that moment.
pub fn from_std_backtrace(text: String, client: &Client) -> TextBacktrace {
    TextBacktrace {
        text,
        current_dir: env::current_dir().ok(),
        frames: FrameBuilder::new(client),
    }
}

/// Returns whether a stack trace that Rust's standard library printed has files.
///
/// A stripped binary prints only names, and they mean nothing. That text also never
/// holds addresses, so [`capture`] gives Flare more to work with.
pub fn has_source_locations(text: &str) -> bool {
    parse_std_backtrace(text)
        .iter()
        .any(|symbol| symbol.file.is_some())
}

/// Returns the loaded binaries and libraries that hold one of `addresses`.
///
/// A binary without a debug ID is left out, because Flare can't link it to a debug
/// file. On Linux, that is a binary that was built without a GNU build ID.
pub fn debug_images(addresses: &[usize]) -> Vec<DebugImage> {
    let mut images = Vec::new();

    TargetSharedLibrary::each(|library| {
        let start = library.actual_load_addr().0;
        let size = library.len();

        // An address before `start` wraps around to a huge number, so it doesn't match.
        if !addresses
            .iter()
            .any(|address| address.wrapping_sub(start) < size)
        {
            return;
        }

        if let Some(debug_id) = library.debug_id().as_ref().and_then(debug_id) {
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

/// Returns the path of a loaded binary, or `None` when the path is empty.
fn code_file(name: &OsStr) -> Option<String> {
    (!name.is_empty()).then(|| name.to_string_lossy().into_owned())
}

/// Turns the ID of a loaded binary into the debug ID of its debug file. This must
/// give the same result as `symbolic`, which reads the ID from the debug file.
fn debug_id(id: &SharedLibraryId) -> Option<DebugId> {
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

impl ResolveFrames for Backtrace {
    fn resolve(mut self: Box<Self>, location: &Frame) -> StackTrace {
        self.inner.resolve();

        let mut functions: Vec<StackFunction<'_>> = self
            .inner
            .frames()
            .iter()
            // The stack can end with an empty address. No code lives there.
            .filter(|frame| !frame.ip().is_null())
            .flat_map(|frame| functions_at(frame.ip() as usize, frame.symbols()))
            .collect();
        if self.in_panic_hook {
            functions.drain(..panic_start(&functions));
        }

        let mut frames: Vec<Frame> = functions
            .into_iter()
            .skip_while(|function| is_internal(&function.name, function.file))
            .map(|function| {
                self.frames.frame(
                    &function.name,
                    function.file,
                    function.line,
                    function.column,
                    function.address,
                )
            })
            .collect();
        // Helpers like `Option::unwrap` sit between the panic machinery and the line
        // that called them, which is the panic location.
        if self.in_panic_hook
            && let Some(index) = frames
                .iter()
                .position(|frame| is_same_place(frame, location))
        {
            frames.drain(..index);
        }

        let addresses: Vec<usize> = frames
            .iter()
            .filter_map(|frame| frame.instruction_addr)
            .collect();

        StackTrace {
            debug_images: debug_images(&addresses),
            frames: with_location_on_top(frames, location_frame(location)),
        }
    }
}

/// One function on the stack.
struct StackFunction<'a> {
    name: String,
    file: Option<&'a Path>,
    line: Option<u32>,
    column: Option<u32>,
    /// The address to send to Flare. See [`functions_at`].
    address: Option<usize>,
}

impl<'a> StackFunction<'a> {
    fn new(symbol: &'a BacktraceSymbol, address: Option<usize>) -> Self {
        Self {
            name: symbol
                .name()
                .map_or_else(|| UNKNOWN.to_owned(), |name| format!("{name:#}")),
            file: symbol.filename(),
            line: symbol.lineno(),
            column: symbol.colno(),
            address,
        }
    }
}

/// Returns the functions at one address of the stack, innermost first.
///
/// An address without symbols still gets a function, because Flare can resolve it.
/// On Linux, almost no address of a stripped binary has a symbol.
///
/// An address with several functions, because the compiler inlined them, is not
/// sent. Flare replaces a frame that has an address with all functions at that
/// address, so every inlined function would show up several times.
fn functions_at(address: usize, symbols: &[BacktraceSymbol]) -> Vec<StackFunction<'_>> {
    match symbols {
        [] => vec![StackFunction {
            name: UNKNOWN.to_owned(),
            file: None,
            line: None,
            column: None,
            address: Some(address),
        }],
        [symbol] => vec![StackFunction::new(symbol, Some(address))],
        symbols => symbols
            .iter()
            .map(|symbol| StackFunction::new(symbol, None))
            .collect(),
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

/// Whether a function is part of the standard library code that starts a panic.
fn starts_panic(name: &str) -> bool {
    let path = name.trim_start_matches(['<', '&']);

    PANIC_START_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(prefix))
}

impl ResolveFrames for TextBacktrace {
    fn resolve(self: Box<Self>, _location: &Frame) -> StackTrace {
        let frames = parse_std_backtrace(&self.text)
            .into_iter()
            .map(|mut symbol| {
                symbol.file = symbol
                    .file
                    .map(|file| full_path(file, self.current_dir.as_deref()));
                symbol
            })
            .skip_while(|symbol| is_internal(&symbol.name, symbol.file.as_deref().map(Path::new)))
            .map(|symbol| {
                self.frames.frame(
                    &symbol.name,
                    symbol.file.as_deref().map(Path::new),
                    symbol.line,
                    symbol.column,
                    None,
                )
            })
            .collect();

        StackTrace {
            frames,
            debug_images: Vec::new(),
        }
    }
}

/// One function in a printed stack trace.
#[derive(Debug, PartialEq, Eq)]
struct TextSymbol {
    name: String,
    file: Option<String>,
    line: Option<u32>,
    column: Option<u32>,
}

/// Reads the text format of `std::backtrace::Backtrace`:
///
/// ```text
///    3: my_app::load_config
///              at ./src/main.rs:12:9
/// ```
fn parse_std_backtrace(text: &str) -> Vec<TextSymbol> {
    let mut symbols: Vec<TextSymbol> = Vec::new();

    for line in text.lines().map(str::trim) {
        if let Some(location) = line.strip_prefix("at ") {
            if let Some(symbol) = symbols.last_mut() {
                let (file, line, column) = parse_location(location);
                symbol.file = Some(file.to_owned());
                symbol.line = line;
                symbol.column = column;
            }
        } else if let Some((number, name)) = line.split_once(": ")
            && number.bytes().all(|byte| byte.is_ascii_digit())
        {
            symbols.push(TextSymbol {
                name: name.to_owned(),
                file: None,
                line: None,
                column: None,
            });
        }
    }

    symbols
}

/// Turns a path that the standard library printed relative to the working folder,
/// like `./src/main.rs`, back into a full path.
fn full_path(file: String, current_dir: Option<&Path>) -> String {
    let relative = file.strip_prefix("./").or_else(|| file.strip_prefix(".\\"));

    match (relative, current_dir) {
        (Some(relative), Some(current_dir)) => {
            current_dir.join(relative).to_string_lossy().into_owned()
        }
        _ => file,
    }
}

/// Splits `file:line:column`. File paths can contain `:` too, so the numbers are
/// taken from the end. The line and column can be missing.
fn parse_location(location: &str) -> (&str, Option<u32>, Option<u32>) {
    let Some((rest, last)) = split_number(location) else {
        return (location, None, None);
    };

    match split_number(rest) {
        Some((file, line)) => (file, Some(line), Some(last)),
        None => (rest, Some(last), None),
    }
}

/// Splits `text:number` at the last `:`. Returns `None` when `text` doesn't end
/// with a number.
fn split_number(text: &str) -> Option<(&str, u32)> {
    let (rest, number) = text.rsplit_once(':')?;

    Some((rest, number.parse().ok()?))
}

impl FrameBuilder {
    fn new(client: &Client) -> Self {
        Self {
            app_crates: client.app_crates().to_vec(),
        }
    }

    fn frame(
        &self,
        name: &str,
        file: Option<&Path>,
        line: Option<u32>,
        column: Option<u32>,
        instruction_addr: Option<usize>,
    ) -> Frame {
        let (class, method) = split_name(name);
        let is_application_frame = is_application_frame(name, file, &self.app_crates);

        Frame {
            file: file.map_or_else(
                || UNKNOWN.to_owned(),
                |file| file.to_string_lossy().into_owned(),
            ),
            line_number: line.unwrap_or(0),
            column_number: column,
            method: Some(method.to_owned()),
            class: class.map(str::to_owned),
            is_application_frame,
            instruction_addr,
        }
    }
}

/// Marks the report location as application code, unless it is in a dependency.
fn location_frame(location: &Frame) -> Frame {
    Frame {
        is_application_frame: !is_dependency(Path::new(&location.file)),
        ..location.clone()
    }
}

/// Puts the frame of the report location on top of the stack trace, unless the
/// stack trace already has a frame for that place.
fn with_location_on_top(mut frames: Vec<Frame>, location: Frame) -> Vec<Frame> {
    if !frames.iter().any(|frame| is_same_place(frame, &location)) {
        frames.insert(0, location);
    }

    frames
}

/// Whether a frame points at the same line as the report location. Debug info has
/// full paths. The report location only has one when the workspace root is known,
/// and stays relative without it, like `src/main.rs`, so only the end of the path
/// has to match.
fn is_same_place(frame: &Frame, location: &Frame) -> bool {
    frame.line_number == location.line_number && Path::new(&frame.file).ends_with(&location.file)
}

fn is_internal(name: &str, file: Option<&Path>) -> bool {
    // Methods show up as `<backtrace::Backtrace>::create` or
    // `<&&flareapp::main_error::MainError<E> as …>::report`, so ignore the leading
    // `<` and `&`.
    let path = name.trim_start_matches(['<', '&']);
    INTERNAL_PREFIXES.iter().any(|prefix| path.starts_with(prefix))
        || INTERNAL_CRATES.contains(&crate_name(name))
        || file.is_some_and(is_internal_file)
        // The panic hook is called through `Box<dyn Fn>`.
        || (name.starts_with("<alloc::boxed::Box<") && name.contains("core::ops::function::Fn"))
        // anyhow's trait methods, like `<Result<T, E> as anyhow::Context<T, E>>::context`.
        || name.contains(" as anyhow::")
}

/// Splits a function name into the part before the last `::` and the function
/// itself. `::` inside `<…>` doesn't count, and generic arguments like
/// `create::<Order>` stay with the function.
fn split_name(name: &str) -> (Option<&str>, &str) {
    let mut depth = 0_i32;
    let mut previous = ' ';
    let mut separators = Vec::new();
    let mut characters = name.char_indices().peekable();

    while let Some((index, character)) = characters.next() {
        match character {
            '<' => depth += 1,
            // The `>` of `->` in a function type doesn't close a `<`.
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

/// Whether `file` is part of a dependency that captures stack traces, like the
/// `backtrace` crate or Flare itself. Builds with `debug = "line-tables-only"`
/// need this, because their function names have no module path.
fn is_internal_file(file: &Path) -> bool {
    is_dependency(file)
        && crate_folder(file)
            .is_some_and(|name| INTERNAL_CRATES.contains(&name.replace('-', "_").as_str()))
}

/// Whether `file` is in the standard library or in a dependency that Cargo
/// downloaded. Cargo's folders are matched without `.cargo`, because Docker images
/// put them in `/usr/local/cargo`:
///
/// - crates.io: `…/registry/src/index.crates.io-1949cf8c6b5b557f/tokio-1.54.1/…`
/// - git: `…/git/checkouts/axum-2b8ad3d5d0c2e5f1/a1b2c3d/…`
/// - the standard library: `/rustc/<commit>/library/…`, or
///   `…/lib/rustlib/src/rust/library/…` with the `rust-src` component
///
/// The whole shape must match, so an app folder like `crates/registry/src` stays
/// app code.
fn is_dependency(file: &Path) -> bool {
    // Windows paths use `\`.
    let file = file.to_string_lossy().replace('\\', "/");
    let parts: Vec<&str> = file.split('/').collect();

    parts.windows(4).any(|window| {
        matches!(window, ["registry", "src", _, crate_folder] if split_version(crate_folder).is_some())
    }) || parts.windows(2).any(|window| match window {
        ["rustc", commit] => !commit.is_empty() && commit.bytes().all(|byte| byte.is_ascii_hexdigit()),
        ["git", "checkouts"] | ["rustlib", "src"] => true,
        _ => false,
    })
}

/// The name of the crate folder that `file` is in, without the version, like
/// `tokio` for `…/registry/src/index/tokio-1.54.1/src/runtime/park.rs`.
fn crate_folder(file: &Path) -> Option<&str> {
    let parts: Vec<&str> = file.iter().filter_map(OsStr::to_str).collect();
    let src = parts.iter().rposition(|part| *part == "src")?;
    let folder = *parts.get(src.checked_sub(1)?)?;

    Some(split_version(folder).map_or(folder, |(name, _)| name))
}

/// Splits the folder of a downloaded crate into its name and version, like
/// `md-5` and `0.10.6` for `md-5-0.10.6`. Returns `None` when the folder has no
/// version.
fn split_version(folder: &str) -> Option<(&str, &str)> {
    folder.match_indices('-').find_map(|(index, _)| {
        let version = folder.get(index + 1..)?;
        is_version(version).then_some((folder.get(..index)?, version))
    })
}

/// Whether `text` is a semver version, like `1.54.1` or `0.2.0-beta.1`.
fn is_version(text: &str) -> bool {
    let is_number = |part: Option<&str>| {
        part.is_some_and(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    };
    let mut parts = text.split('.');

    is_number(parts.next())
        && is_number(parts.next())
        && parts
            .next()
            .is_some_and(|patch| patch.starts_with(|c: char| c.is_ascii_digit()))
}

/// Returns the crate a function belongs to: the first part of its name.
fn crate_name(name: &str) -> &str {
    let name = name.trim_start_matches(['<', '&']);
    name.split("::").next().unwrap_or(name)
}

/// Decides whether a frame is your code. The file decides first: code in the
/// standard library or in a dependency isn't, even when it runs a trait method for
/// one of your types. Only a dependency that you marked with `Config::app_crate`
/// is. Without a file, the crate name decides.
fn is_application_frame(name: &str, file: Option<&Path>, app_crates: &[String]) -> bool {
    if let Some(file) = file {
        return !is_dependency(file)
            || crate_folder(file)
                .is_some_and(|folder| app_crates.contains(&folder.replace('-', "_")));
    }

    app_crates
        .iter()
        .any(|app_crate| app_crate == crate_name(name))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn the_panic_hook_call_through_a_box_is_internal() {
        assert!(is_internal(
            "<alloc::boxed::Box<F,A> as core::ops::function::Fn<Args>>::call",
            None
        ));
    }

    fn function(name: &str) -> StackFunction<'_> {
        StackFunction {
            name: name.to_owned(),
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
    fn only_the_top_of_the_stack_is_removed() {
        let text = "   0: flareapp::report_with_frames
   1: my_app::main
   2: flareapp::report_error
";
        let backtrace = Box::new(TextBacktrace {
            text: text.to_owned(),
            current_dir: None,
            frames: FrameBuilder { app_crates: vec![] },
        });

        let frames = backtrace.resolve(&located_frame("src/main.rs", 1)).frames;

        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].method.as_deref(), Some("main"));
    }

    #[test]
    fn the_crate_folder_of_a_dependency_has_no_version() {
        let tokio =
            Path::new("/home/me/.cargo/registry/src/index/tokio-1.54.1/src/runtime/park.rs");

        assert_eq!(crate_folder(tokio), Some("tokio"));
    }

    #[test]
    fn the_crate_folder_of_a_workspace_crate_is_its_folder() {
        let file = Path::new("/app/crates/flareapp/src/lib.rs");

        assert_eq!(crate_folder(file), Some("flareapp"));
    }

    #[test]
    fn a_file_outside_a_src_folder_has_no_crate_folder() {
        assert_eq!(crate_folder(Path::new("/app/main.rs")), None);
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
    fn app_crates_decide_when_the_file_is_unknown() {
        let app_crates = ["my_app".to_owned()];

        assert!(is_application_frame("my_app::main", None, &app_crates));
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

    #[cfg(windows)]
    #[test]
    fn frames_of_internal_crates_on_windows_are_internal() {
        let flareapp = r"C:\Users\me\.cargo\registry\src\index.crates.io-1949cf8c6b5b557f\flareapp-backtrace-0.1.0\src\lib.rs";

        assert!(is_internal("capture", Some(Path::new(flareapp))));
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
        assert!(!is_application_frame("charge", Some(billing), &[]));
    }

    #[test]
    fn splits_crate_folders_at_the_version() {
        assert_eq!(split_version("tokio-1.54.1"), Some(("tokio", "1.54.1")));
        assert_eq!(split_version("md-5-0.10.6"), Some(("md-5", "0.10.6")));
        assert_eq!(
            split_version("flareapp-backtrace-0.2.0-beta.1"),
            Some(("flareapp-backtrace", "0.2.0-beta.1"))
        );
        assert_eq!(split_version("users-2"), None);
    }

    #[test]
    fn relative_paths_of_std_backtraces_become_full_paths() {
        let backtrace = Box::new(TextBacktrace {
            text: "   0: my_app::load_config\n             at ./src/main.rs:12:9\n".to_owned(),
            current_dir: Some(PathBuf::from("/app")),
            frames: FrameBuilder { app_crates: vec![] },
        });

        let frames = backtrace.resolve(&located_frame("src/main.rs", 12)).frames;

        let expected = Path::new("/app").join("src/main.rs");
        assert_eq!(frames[0].file, expected.to_string_lossy());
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
    fn reads_the_std_backtrace_format() {
        let text = "   0: std::backtrace::Backtrace::create
             at /rustc/abc/library/std/src/backtrace.rs:331:13
   1: anyhow::error::<impl anyhow::Error>::msg
             at /home/me/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/anyhow-1.0.104/src/error.rs:83:36
   2: my_app::load_config
             at ./src/main.rs:12:9
   3: main
";

        let symbols = parse_std_backtrace(text);

        assert_eq!(symbols.len(), 4);
        assert_eq!(
            symbols[2],
            TextSymbol {
                name: "my_app::load_config".to_owned(),
                file: Some("./src/main.rs".to_owned()),
                line: Some(12),
                column: Some(9),
            }
        );
        assert_eq!(symbols[3].file, None);
    }

    #[test]
    fn reads_locations_without_a_column() {
        assert_eq!(
            parse_location("src/main.rs:12"),
            ("src/main.rs", Some(12), None)
        );
    }

    #[test]
    fn reads_locations_with_a_colon_in_the_path() {
        assert_eq!(
            parse_location("C:/app/src/main.rs:12:9"),
            ("C:/app/src/main.rs", Some(12), Some(9))
        );
    }

    #[test]
    fn keeps_locations_without_numbers_as_they_are() {
        assert_eq!(parse_location("<unknown>"), ("<unknown>", None, None));
    }

    #[test]
    fn text_backtraces_skip_the_capturing_frames() {
        let text = "   0: std::backtrace::Backtrace::create
             at /rustc/abc/library/std/src/backtrace.rs:331:13
   1: <anyhow::Error>::msg
             at /home/me/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/anyhow-1.0.104/src/error.rs:83:36
   2: my_app::load_config
             at /app/src/main.rs:12:9
";
        let backtrace = Box::new(TextBacktrace {
            text: text.to_owned(),
            current_dir: None,
            frames: FrameBuilder {
                app_crates: vec!["my_app".to_owned()],
            },
        });

        let frames = backtrace.resolve(&located_frame("src/main.rs", 1)).frames;

        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].class.as_deref(), Some("my_app"));
        assert_eq!(frames[0].method.as_deref(), Some("load_config"));
        assert!(frames[0].is_application_frame);
    }

    #[test]
    fn text_with_a_file_has_source_locations() {
        let text = "   0: my_app::load_config
             at ./src/main.rs:12:9
   1: main
";

        assert!(has_source_locations(text));
    }

    #[test]
    fn text_of_a_stripped_binary_has_no_source_locations() {
        let text = "   0: __mh_execute_header
   1: __mh_execute_header
";

        assert!(!has_source_locations(text));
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
    fn text_backtraces_have_no_addresses_or_debug_images() {
        let backtrace = Box::new(TextBacktrace {
            text: "   0: my_app::load_config\n".to_owned(),
            current_dir: None,
            frames: FrameBuilder { app_crates: vec![] },
        });

        let stack_trace = backtrace.resolve(&located_frame("src/main.rs", 1));

        assert_eq!(stack_trace.frames[0].instruction_addr, None);
        assert_eq!(stack_trace.debug_images, Vec::new());
    }

    #[test]
    fn a_mach_o_uuid_is_the_debug_id() {
        let id = SharedLibraryId::Uuid([
            0xf1, 0x2a, 0x7d, 0xb2, 0x03, 0xd7, 0x37, 0x0d, 0xa8, 0x20, 0x10, 0x74, 0x02, 0xc0,
            0xc6, 0xe7,
        ]);

        assert_eq!(
            debug_id(&id).unwrap().to_string(),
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
            debug_id(&id).unwrap().to_string(),
            "87a973a3-84e7-838e-3260-432328995b69"
        );
    }

    #[test]
    fn a_short_build_id_is_filled_with_zeros() {
        let id = SharedLibraryId::GnuBuildId(vec![0xa3, 0x73, 0xa9, 0x87]);

        assert_eq!(
            debug_id(&id).unwrap().to_string(),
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
            debug_id(&SharedLibraryId::PdbSignature(guid, 10))
                .unwrap()
                .to_string(),
            "87a973a3-84e7-838e-3260-432328995b69-a"
        );
    }

    #[test]
    fn a_pe_signature_has_no_debug_id() {
        assert_eq!(debug_id(&SharedLibraryId::PeSignature(1, 2)), None);
    }

    #[test]
    fn an_empty_build_id_has_no_debug_id() {
        assert_eq!(debug_id(&SharedLibraryId::GnuBuildId(Vec::new())), None);
    }

    #[test]
    fn a_binary_without_a_path_has_no_code_file() {
        assert_eq!(code_file(OsStr::new("")), None);
        assert_eq!(
            code_file(OsStr::new("/usr/lib/libc.so.6")).as_deref(),
            Some("/usr/lib/libc.so.6")
        );
    }

    #[test]
    fn no_addresses_need_no_debug_images() {
        assert_eq!(debug_images(&[]), Vec::new());
    }

    #[test]
    fn resolves_a_real_stack_trace() {
        let backtrace = Box::new(Backtrace {
            inner: backtrace::Backtrace::new_unresolved(),
            frames: FrameBuilder {
                app_crates: vec!["flareapp_backtrace".to_owned()],
            },
            in_panic_hook: false,
        });

        let frames = backtrace.resolve(&located_frame("src/lib.rs", 1)).frames;

        // This test lives in an internal crate, so its own frames are removed too.
        assert!(frames.len() > 1);
        assert!(frames.iter().all(|frame| {
            let class = frame.class.as_deref().unwrap_or_default();
            !class.starts_with("backtrace::") && !class.starts_with("flareapp_backtrace::")
        }));
    }

    fn located_frame(file: &str, line_number: u32) -> Frame {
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

    #[test]
    fn a_report_location_in_a_dependency_is_not_application_code() {
        let location = located_frame(
            "/cargo/registry/src/index.crates.io-1949cf8c6b5b557f/axum-0.8.9/src/lib.rs",
            5,
        );

        assert!(!location_frame(&location).is_application_frame);
    }

    #[test]
    fn a_report_location_in_the_app_is_application_code() {
        let location = located_frame("/app/src/main.rs", 5);

        assert!(location_frame(&location).is_application_frame);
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
