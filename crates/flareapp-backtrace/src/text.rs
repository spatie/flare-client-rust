//! Reads a stack trace in the text format of the standard library, like the stack
//! trace in an `anyhow::Error`.

use std::path::{Path, PathBuf};

use flareapp_core::{Frame, ResolveFrames, StackTrace};

use crate::frames::{FrameBuilder, is_internal};

/// A stack trace in the text format of Rust's standard library, read on the worker
/// thread.
#[derive(Debug)]
pub struct TextBacktrace {
    pub(crate) text: String,
    /// The working folder when the text was printed. The standard library prints
    /// paths inside it as relative paths, like `./src/main.rs`.
    pub(crate) current_dir: Option<PathBuf>,
    pub(crate) frame_builder: FrameBuilder,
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
                self.frame_builder.frame(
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

/// Returns whether a stack trace that Rust's standard library printed has files.
///
/// A stripped binary prints only names, and they mean nothing. That text also never
/// holds addresses, so [`capture`](crate::capture) gives Flare more to work with.
pub fn has_source_locations(text: &str) -> bool {
    parse_std_backtrace(text)
        .iter()
        .any(|symbol| symbol.file.is_some())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{located_frame, no_app_crates};

    /// Returns a text stack trace that marks no crate as application code.
    fn text_backtrace(text: &str, current_dir: Option<&str>) -> TextBacktrace {
        TextBacktrace {
            text: text.to_owned(),
            current_dir: current_dir.map(PathBuf::from),
            frame_builder: no_app_crates(),
        }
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
    fn only_the_top_of_the_stack_is_removed() {
        let text = "   0: flareapp::report_with_frames
   1: my_app::main
   2: flareapp::report_error
";
        let backtrace = Box::new(text_backtrace(text, None));

        let frames = backtrace.resolve(&located_frame("src/main.rs", 1)).frames;

        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].method.as_deref(), Some("main"));
    }

    #[test]
    fn relative_paths_of_std_backtraces_become_full_paths() {
        let backtrace = Box::new(text_backtrace(
            "   0: my_app::load_config\n             at ./src/main.rs:12:9\n",
            Some("/app"),
        ));

        let frames = backtrace.resolve(&located_frame("src/main.rs", 12)).frames;

        let expected = Path::new("/app").join("src/main.rs");
        assert_eq!(frames[0].file, expected.to_string_lossy());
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
        let backtrace = Box::new(text_backtrace(text, None));

        let frames = backtrace.resolve(&located_frame("src/main.rs", 1)).frames;

        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].class.as_deref(), Some("my_app"));
        assert_eq!(frames[0].method.as_deref(), Some("load_config"));
        assert!(frames[0].is_application_frame);
    }

    #[test]
    fn text_backtraces_have_no_addresses_or_debug_images() {
        let backtrace = Box::new(text_backtrace("   0: my_app::load_config\n", None));

        let stack_trace = backtrace.resolve(&located_frame("src/main.rs", 1));

        assert_eq!(stack_trace.frames[0].instruction_addr, None);
        assert_eq!(stack_trace.debug_images, Vec::new());
    }
}
