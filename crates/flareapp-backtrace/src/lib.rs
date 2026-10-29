//! Captures stack traces for Flare reports.
//!
//! [`capture`] only records the raw addresses of the stack, which takes
//! microseconds. [`from_std_backtrace`] reads a stack trace that Rust's standard
//! library captured, like the one in an `anyhow::Error`. The worker thread later
//! turns them into function names, files and lines, decides which frames are your
//! code, and reads code snippets.
//!
//! Release builds need debug line info for files and lines:
//!
//! ```toml
//! [profile.release]
//! debug = "line-tables-only"
//! ```
//!
//! Without it, frames still have function names.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use flareapp_core::{Client, Frame, ResolveFrames};

/// How many lines a code snippet shows before and after the line of a frame.
const SNIPPET_LINES_AROUND: u32 = 15;

/// Lines longer than this are cut in code snippets.
const MAX_SNIPPET_LINE_CHARS: usize = 1000;

/// Source files bigger than this are not read for snippets.
const MAX_SOURCE_FILE_BYTES: u64 = 1024 * 1024;

/// Function name prefixes of frames that are part of capturing the stack trace or
/// of the panic machinery. These frames are removed from the top of the stack.
const INTERNAL_PREFIXES: &[&str] = &[
    "backtrace::",
    "std::backtrace",
    "anyhow::",
    "flareapp_backtrace::capture",
    "flareapp::report_",
    "flareapp::main_error::MainError",
    "flareapp::main_error::report_boxed",
    "flareapp_panic::",
    "flareapp_anyhow::",
    "std::panicking::",
    "core::panicking::",
    "std::panic::",
    "std::sys::backtrace::",
    "rust_begin_unwind",
    "__rustc::",
];

/// Paths of source files that belong to the standard library or to dependencies.
const DEPENDENCY_PATHS: &[&str] = &["/rustc/", "/.cargo/registry/", "/.cargo/git/", "/rustlib/"];

/// A captured stack trace that isn't resolved yet.
#[derive(Debug)]
pub struct Backtrace {
    inner: backtrace::Backtrace,
    frames: FrameBuilder,
}

/// A stack trace in the text format of Rust's standard library, read on the worker
/// thread.
#[derive(Debug)]
pub struct TextBacktrace {
    text: String,
    frames: FrameBuilder,
}

/// Turns function names and source locations into Flare frames, using the client's
/// settings to decide which frames are application code.
#[derive(Debug)]
struct FrameBuilder {
    app_crates: Vec<String>,
    application_path: Option<PathBuf>,
}

/// Captures the stack trace of the current thread.
///
/// Uses the client's settings to decide later which frames are application code.
pub fn capture(client: &Client) -> Backtrace {
    Backtrace {
        inner: backtrace::Backtrace::new_unresolved(),
        frames: FrameBuilder::new(client),
    }
}

/// Reads a stack trace that Rust's standard library printed, like
/// `std::backtrace::Backtrace::to_string()`. Lines that don't fit the format are
/// skipped.
pub fn from_std_backtrace(text: String, client: &Client) -> TextBacktrace {
    TextBacktrace {
        text,
        frames: FrameBuilder::new(client),
    }
}

impl ResolveFrames for Backtrace {
    fn resolve(mut self: Box<Self>) -> Vec<Frame> {
        self.inner.resolve();

        // One address can hold several functions when the compiler inlined them, so
        // every symbol becomes its own frame.
        self.inner
            .frames()
            .iter()
            .flat_map(backtrace::BacktraceFrame::symbols)
            .map(|symbol| {
                let name = symbol
                    .name()
                    .map_or_else(|| "<unknown>".to_owned(), |name| format!("{name:#}"));
                (name, symbol)
            })
            .skip_while(|(name, _)| is_internal(name))
            .map(|(name, symbol)| {
                self.frames
                    .frame(&name, symbol.filename(), symbol.lineno(), symbol.colno())
            })
            .collect()
    }
}

impl ResolveFrames for TextBacktrace {
    fn resolve(self: Box<Self>) -> Vec<Frame> {
        parse_std_backtrace(&self.text)
            .into_iter()
            .skip_while(|symbol| is_internal(&symbol.name))
            .map(|symbol| {
                self.frames.frame(
                    &symbol.name,
                    symbol.file.as_deref().map(Path::new),
                    symbol.line,
                    symbol.column,
                )
            })
            .collect()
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

/// Splits `file:line:column`. File paths can contain `:` too, so the numbers are
/// taken from the end.
fn parse_location(location: &str) -> (&str, Option<u32>, Option<u32>) {
    let mut parts = location.rsplitn(3, ':');
    let last = parts.next().and_then(|part| part.parse().ok());
    let middle = parts.next();
    let rest = parts.next();

    match (rest, middle.and_then(|part| part.parse().ok())) {
        (Some(file), Some(line)) => (file, Some(line), last),
        _ => match location.rsplit_once(':') {
            Some((file, _)) if last.is_some() => (file, last, None),
            _ => (location, None, None),
        },
    }
}

impl FrameBuilder {
    fn new(client: &Client) -> Self {
        Self {
            app_crates: client.app_crates().to_vec(),
            application_path: client.application_path().map(PathBuf::from),
        }
    }

    fn frame(
        &self,
        name: &str,
        file: Option<&Path>,
        line: Option<u32>,
        column: Option<u32>,
    ) -> Frame {
        let (class, method) = split_name(name);
        let is_application_frame = is_application_frame(name, file, &self.app_crates);
        let line_number = line.unwrap_or(0);

        let code_snippet = match file {
            Some(file) if is_application_frame && line_number > 0 => {
                read_snippet(&self.source_path(file), line_number)
            }
            _ => None,
        };

        Frame {
            file: file.map_or_else(
                || "<unknown>".to_owned(),
                |file| file.to_string_lossy().into_owned(),
            ),
            line_number,
            column_number: column,
            method: Some(method.to_owned()),
            class: class.map(str::to_owned),
            code_snippet,
            is_application_frame,
        }
    }

    /// Relative paths in debug info are relative to the folder the app was built in.
    fn source_path(&self, file: &Path) -> PathBuf {
        match &self.application_path {
            Some(root) if file.is_relative() => root.join(file),
            _ => file.to_path_buf(),
        }
    }
}

fn is_internal(name: &str) -> bool {
    // Methods show up as `<backtrace::Backtrace>::create` or
    // `<&&flareapp::main_error::MainError<E> as …>::report`, so ignore the leading
    // `<` and `&`.
    let path = name.trim_start_matches(['<', '&']);
    INTERNAL_PREFIXES.iter().any(|prefix| path.starts_with(prefix))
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

    let is_generic_arguments = |index: usize| {
        name.get(index + 2..)
            .is_some_and(|rest| rest.starts_with('<'))
    };
    let separator = match separators.as_slice() {
        [.., before, last] if is_generic_arguments(*last) => Some(*before),
        [.., last] if !is_generic_arguments(*last) => Some(*last),
        _ => None,
    };

    match separator {
        Some(index) => (name.get(..index), name.get(index + 2..).unwrap_or_default()),
        None => (None, name),
    }
}

/// Returns the crate a function belongs to: the first part of its name.
fn crate_name(name: &str) -> &str {
    let name = name.trim_start_matches(['<', '&']);
    name.split("::").next().unwrap_or(name)
}

/// Decides whether a frame is your code. The file decides first: code in the
/// standard library or in a dependency never is, even when it runs a trait method
/// for one of your types. Without a file, the crate name decides.
fn is_application_frame(name: &str, file: Option<&Path>, app_crates: &[String]) -> bool {
    if let Some(file) = file {
        let file = file.to_string_lossy();
        return !DEPENDENCY_PATHS.iter().any(|path| file.contains(path));
    }

    app_crates
        .iter()
        .any(|app_crate| app_crate == crate_name(name))
}

/// Reads the lines around `line` from a source file, when the file exists.
fn read_snippet(path: &Path, line: u32) -> Option<BTreeMap<u32, String>> {
    let metadata = fs::metadata(path).ok()?;
    if metadata.len() > MAX_SOURCE_FILE_BYTES {
        return None;
    }

    let source = fs::read_to_string(path).ok()?;
    let first = line.saturating_sub(SNIPPET_LINES_AROUND).max(1);
    let last = line.saturating_add(SNIPPET_LINES_AROUND);

    let snippet: BTreeMap<u32, String> = (1..)
        .zip(source.lines())
        .skip_while(|(number, _)| *number < first)
        .take_while(|(number, _)| *number <= last)
        .map(|(number, text)| (number, text.chars().take(MAX_SNIPPET_LINE_CHARS).collect()))
        .collect();

    (!snippet.is_empty()).then_some(snippet)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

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
    fn detects_internal_frames() {
        assert!(is_internal("backtrace::backtrace::trace"));
        assert!(is_internal(
            "<backtrace::capture::Backtrace>::new_unresolved"
        ));
        assert!(is_internal("std::panicking::begin_panic_handler"));
        assert!(is_internal("flareapp::report_error_with"));
        assert!(is_internal(
            "flareapp_anyhow::report_with::<flareapp_anyhow::report::{closure#0}>"
        ));
        assert!(is_internal(
            "<alloc::boxed::Box<F,A> as core::ops::function::Fn<Args>>::call"
        ));
        assert!(!is_internal("my_app::main"));
    }

    #[test]
    fn reporting_the_error_of_main_is_internal() {
        assert!(is_internal(
            "<&&flareapp::main_error::MainError<my_app::Failed> as \
             flareapp::main_error::ReportMainError>::report"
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
        let axum = Path::new("/home/me/.cargo/registry/src/axum-0.8.9/src/handler/mod.rs");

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
        let registry = Path::new("/home/me/.cargo/registry/src/tokio-1.54.1/src/lib.rs");

        assert!(!is_application_frame("tokio::run", Some(registry), &[]));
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
    fn reads_the_lines_around_a_frame() {
        let path = std::env::temp_dir().join(format!("flareapp-snippet-{}.rs", std::process::id()));
        let mut file = fs::File::create(&path).unwrap();
        for number in 1..=40 {
            writeln!(file, "line {number}").unwrap();
        }

        let snippet = read_snippet(&path, 20).unwrap();
        fs::remove_file(&path).unwrap();

        assert_eq!(snippet.keys().next(), Some(&5));
        assert_eq!(snippet.keys().last(), Some(&35));
        assert_eq!(snippet.get(&20).map(String::as_str), Some("line 20"));
    }

    #[test]
    fn snippets_start_at_the_first_line() {
        let path = std::env::temp_dir().join(format!("flareapp-start-{}.rs", std::process::id()));
        fs::write(&path, "fn main() {\n    panic!()\n}\n").unwrap();

        let snippet = read_snippet(&path, 2).unwrap();
        fs::remove_file(&path).unwrap();

        assert_eq!(snippet.len(), 3);
        assert_eq!(snippet.get(&1).map(String::as_str), Some("fn main() {"));
    }

    #[test]
    fn reads_the_std_backtrace_format() {
        let text = "   0: std::backtrace::Backtrace::create
             at /rustc/abc/library/std/src/backtrace.rs:331:13
   1: anyhow::error::<impl anyhow::Error>::msg
             at /home/me/.cargo/registry/src/anyhow-1.0.104/src/error.rs:83:36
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
             at /home/me/.cargo/registry/src/anyhow-1.0.104/src/error.rs:83:36
   2: my_app::load_config
             at /app/src/main.rs:12:9
";
        let backtrace = Box::new(TextBacktrace {
            text: text.to_owned(),
            frames: FrameBuilder {
                app_crates: vec!["my_app".to_owned()],
                application_path: None,
            },
        });

        let frames = backtrace.resolve();

        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].class.as_deref(), Some("my_app"));
        assert_eq!(frames[0].method.as_deref(), Some("load_config"));
        assert!(frames[0].is_application_frame);
    }

    #[test]
    fn missing_files_have_no_snippet() {
        assert_eq!(read_snippet(Path::new("/does/not/exist.rs"), 3), None);
    }

    #[test]
    fn resolves_a_real_stack_trace() {
        let backtrace = Box::new(Backtrace {
            inner: backtrace::Backtrace::new_unresolved(),
            frames: FrameBuilder {
                app_crates: vec!["flareapp_backtrace".to_owned()],
                application_path: Some(env!("CARGO_MANIFEST_DIR").into()),
            },
        });

        let frames = backtrace.resolve();
        let this_test = frames
            .iter()
            .find(|frame| frame.method.as_deref() == Some("resolves_a_real_stack_trace"))
            .unwrap();

        assert_eq!(
            this_test.class.as_deref(),
            Some("flareapp_backtrace::tests")
        );
        assert!(this_test.is_application_frame);
        assert!(this_test.file.ends_with("lib.rs"));
        assert!(this_test.line_number > 0);
        assert!(this_test.code_snippet.is_some());
        assert!(
            !frames[0]
                .class
                .as_deref()
                .unwrap_or("")
                .starts_with("backtrace::")
        );
    }
}
