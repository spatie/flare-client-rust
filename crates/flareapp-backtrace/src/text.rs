//! Reads a stack trace in the text format of the standard library, like the stack
//! trace in an `anyhow::Error`.
//!
//! The standard library prints a stack trace in two formats. The short format of
//! `{}` has function names, files and lines. The full format of `{:#}` also has the
//! address of each frame. Flare resolves these addresses with an uploaded debug
//! file, so the full format is also useful for a stripped binary.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use flareapp_core::{Frame, ResolveFrames, StackTrace};

use crate::debug_images::debug_images;
use crate::frames::{FrameBuilder, StackFunction, instruction_addresses};

/// The integer types that the full format puts after the value of a const generic
/// argument, like `5usize` in `with_capacity::<5usize>`.
const INTEGER_TYPES: &[&str] = &[
    "usize", "isize", "u128", "i128", "u64", "i64", "u32", "i32", "u16", "i16", "u8", "i8",
];

/// A stack trace in the text format of the standard library. The worker thread
/// reads the text.
#[derive(Debug)]
pub struct TextBacktrace {
    pub(crate) text: String,
    /// The working folder of the process when the app called
    /// [`from_std_backtrace`](crate::from_std_backtrace). The standard library
    /// prints the paths inside this folder as relative paths, like `./src/main.rs`.
    pub(crate) current_dir: Option<PathBuf>,
    pub(crate) frame_builder: FrameBuilder,
}

impl ResolveFrames for TextBacktrace {
    // The text starts where the standard library captured it, like where an
    // `anyhow` error was created. That is not the report location, so the report
    // location does not go on top, unlike in `Backtrace`.
    fn resolve(self: Box<Self>, _location: &Frame) -> StackTrace {
        let symbols = parse_std_backtrace(&self.text, self.current_dir.as_deref());
        let functions = symbols.iter().map(|symbol| StackFunction {
            name: Cow::Borrowed(symbol.name.as_str()),
            file: symbol.file.as_deref(),
            line: symbol.line,
            column: symbol.column,
            address: symbol.address,
        });
        let frames = self.frame_builder.frames(functions);

        StackTrace {
            debug_images: debug_images(&instruction_addresses(&frames)),
            frames,
        }
    }
}

/// Returns whether a stack trace that the standard library printed has files.
///
/// The stack trace of a stripped binary has only function names, and those names
/// are useless, like `__mh_execute_header`. In the short format, such a stack
/// trace has nothing that Flare can use. The full format of `{:#}` also has the
/// address of each frame, and Flare can resolve these addresses. So a stack trace
/// in the full format is useful without files, and this function is not needed.
#[deprecated(
    since = "0.3.3",
    note = "format the stack trace with `{:#}`, because Flare can resolve the addresses of that format, also without files"
)]
pub fn has_source_locations(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        // A location line belongs to the function line above it.
        .skip_while(|line| function_name(line).is_none())
        .any(|line| line.starts_with("at "))
}

/// One function in a printed stack trace.
#[derive(Debug, PartialEq, Eq)]
struct TextSymbol {
    name: String,
    file: Option<PathBuf>,
    line: Option<u32>,
    column: Option<u32>,
    /// The address to send to Flare. Only the full format has addresses. See
    /// [`remove_shared_addresses`].
    address: Option<usize>,
}

/// Reads the short or the full text format of `std::backtrace::Backtrace`:
///
/// ```text
///    3: my_app::load_config
///              at ./src/main.rs:12:9
///    3:        0x1004c8f2c - my_app[1a2b3c4d5e6f7a8b]::load_config
///                                at /app/src/main.rs:12:9
/// ```
///
/// A relative path becomes a full path inside `current_dir`. See [`full_path`].
/// The function names of the full format lose the parts that the short format
/// does not have. See [`short_name`]. The line at address 0 that ends a stack
/// trace on Linux is left out, as the native capture does.
fn parse_std_backtrace(text: &str, current_dir: Option<&Path>) -> Vec<TextSymbol> {
    let mut symbols: Vec<TextSymbol> = Vec::new();

    for line in text.lines().map(str::trim) {
        if let Some(location) = line.strip_prefix("at ") {
            if let Some(symbol) = symbols.last_mut() {
                let (file, line, column) = parse_location(location);
                symbol.file = Some(full_path(file, current_dir));
                symbol.line = line;
                symbol.column = column;
            }
        } else if let Some(name) = function_name(line) {
            let (address, name) = split_address(name);
            symbols.push(TextSymbol {
                name: short_name(name),
                file: None,
                line: None,
                column: None,
                address,
            });
        }
    }
    symbols.retain(|symbol| symbol.address != Some(0));
    remove_shared_addresses(&mut symbols);

    symbols
}

/// Splits the address from the function name of a line in the full format, like
/// `0x1004c8f2c - my_app::load_config`. Returns no address for a line in the short
/// format.
fn split_address(text: &str) -> (Option<usize>, &str) {
    let address = text
        .trim_start()
        .strip_prefix("0x")
        .and_then(|rest| rest.split_once(" - "))
        .and_then(|(hex, name)| Some((usize::from_str_radix(hex, 16).ok()?, name)));

    match address {
        Some((address, name)) => (Some(address), name),
        None => (None, text),
    }
}

/// Removes the address from the functions that share a frame with other functions.
///
/// The full format prints one line for each function. When the compiler inlined
/// functions into a frame, the line of each of these functions has the address of
/// that frame. Flare replaces a frame that has an address with all the functions
/// at that address. So these functions get no address, as in
/// `native::functions_at`.
///
/// A function that calls itself from the same line also repeats the address. So a
/// line with the same function as the first line of a frame starts a new frame.
fn remove_shared_addresses(symbols: &mut [TextSymbol]) {
    let mut start = 0;

    while let Some(rest) = symbols.get_mut(start..) {
        let length = first_frame_length(rest);
        if length == 0 {
            break;
        }
        if length > 1 {
            for symbol in rest.iter_mut().take(length) {
                symbol.address = None;
            }
        }
        start += length;
    }
}

/// Returns how many lines the first frame of `symbols` has. A line without an
/// address is a frame of its own.
fn first_frame_length(symbols: &[TextSymbol]) -> usize {
    let Some((first, others)) = symbols.split_first() else {
        return 0;
    };
    if first.address.is_none() {
        return 1;
    }
    let inlined = others
        .iter()
        .take_while(|symbol| symbol.address == first.address && symbol.name != first.name)
        .count();

    1 + inlined
}

/// Returns a function name of the full format in the form of the short format.
/// The full format adds three things:
///
/// - a hash after each crate name in new symbol names, like `std[15f51b41b433de00]`,
/// - a hash at the end of old symbol names, like `::h1a2b3c4d5e6f7a8b`,
/// - the type of a const generic value in new symbol names, like `5usize`.
///
/// The Flare client needs the names of the short format, because the rules for
/// the frames that captured the stack trace match on names like `std::backtrace`.
fn short_name(name: &str) -> String {
    without_integer_types(&without_crate_hashes(without_legacy_hash(name)))
}

/// Removes the hash at the end of an old symbol name, like `::h1a2b3c4d5e6f7a8b`.
fn without_legacy_hash(name: &str) -> &str {
    match name.rsplit_once("::h") {
        Some((path, hash)) if hash.len() == 16 && is_hex(hash) => path,
        _ => name,
    }
}

/// Removes the hash after each crate name, like `[15f51b41b433de00]` in
/// `std[15f51b41b433de00]::rt`. A hash always comes right after a name, so a
/// slice type like `<[u8]>` keeps its brackets.
fn without_crate_hashes(name: &str) -> String {
    let mut short = String::with_capacity(name.len());
    let mut rest = name;

    while let Some((before, after)) = rest.split_once('[') {
        short.push_str(before);
        match after.split_once(']') {
            Some((hash, after_hash)) if short.ends_with(is_name_character) && is_hex(hash) => {
                rest = after_hash;
            }
            _ => {
                short.push('[');
                rest = after;
            }
        }
    }
    short.push_str(rest);

    short
}

/// Removes the type after the value of each const generic argument, like `usize`
/// in `with_capacity::<5usize>`.
fn without_integer_types(name: &str) -> String {
    name.split_inclusive(|character| !is_name_character(character))
        .fold(String::with_capacity(name.len()), |mut short, piece| {
            let word = piece.trim_end_matches(|character| !is_name_character(character));
            short.push_str(without_integer_type(word));
            short.push_str(piece.get(word.len()..).unwrap_or_default());

            short
        })
}

/// Returns the value of a word like `5usize` without its type. A Rust name never
/// starts with a digit, so a word of digits and an integer type is a value.
/// Returns other words unchanged.
fn without_integer_type(word: &str) -> &str {
    INTEGER_TYPES
        .iter()
        .find_map(|integer_type| word.strip_suffix(integer_type))
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .unwrap_or(word)
}

/// Returns whether a character can be part of a Rust name.
fn is_name_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// Returns whether `text` is a hexadecimal number.
fn is_hex(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Returns the function name of a numbered line, like `3: my_app::load_config`.
fn function_name(line: &str) -> Option<&str> {
    let (number, name) = line.split_once(": ")?;

    number
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then_some(name)
}

/// Turns a path that the standard library printed relative to the working folder,
/// like `./src/main.rs`, back into a full path.
fn full_path(file: &str, current_dir: Option<&Path>) -> PathBuf {
    let relative = file.strip_prefix("./").or_else(|| file.strip_prefix(".\\"));

    match (relative, current_dir) {
        (Some(relative), Some(current_dir)) => current_dir.join(relative),
        _ => PathBuf::from(file),
    }
}

/// Splits `file:line:column`. File paths can contain `:` too, so the function
/// takes the numbers from the end. The line and column can be missing.
fn parse_location(location: &str) -> (&str, Option<u32>, Option<u32>) {
    let Some((rest, last)) = split_number(location) else {
        return (location, None, None);
    };

    match split_number(rest) {
        Some((file, line)) => (file, Some(line), Some(last)),
        None => (rest, Some(last), None),
    }
}

/// Splits `text:number` at the last `:`. Returns `None` when `text` does not end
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

        let symbols = parse_std_backtrace(text, None);

        assert_eq!(symbols.len(), 4);
        assert_eq!(
            symbols[2],
            TextSymbol {
                name: "my_app::load_config".to_owned(),
                file: Some(PathBuf::from("./src/main.rs")),
                line: Some(12),
                column: Some(9),
                address: None,
            }
        );
        assert_eq!(symbols[3].file, None);
    }

    #[test]
    fn reads_the_full_format() {
        let text = "   4:        0x1031790bc - <anyhow[abea8074465f1aa9]::Error as core[e5a5d44af443baf0]::convert::From<laravel[7166bc9f07608398]::error::Message>>::from
                               at /home/me/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/anyhow-1.0.104/src/backtrace.rs:10:14
   5:        0x100fbdce0 - app[73aa4785944f558]::http::handlers::diagnostics::error::{closure#0}
                               at /app/src/http/handlers/diagnostics.rs:8:9
";

        let symbols = parse_std_backtrace(text, None);

        assert_eq!(
            symbols[0].name,
            "<anyhow::Error as core::convert::From<laravel::error::Message>>::from"
        );
        assert_eq!(
            symbols[1],
            TextSymbol {
                name: "app::http::handlers::diagnostics::error::{closure#0}".to_owned(),
                file: Some(PathBuf::from("/app/src/http/handlers/diagnostics.rs")),
                line: Some(8),
                column: Some(9),
                address: Some(0x1_00fb_dce0),
            }
        );
    }

    #[test]
    fn full_names_become_short_names() {
        assert_eq!(
            short_name("std[15f51b41b433de00]::rt::lang_start::<()>"),
            "std::rt::lang_start::<()>"
        );
        assert_eq!(
            short_name("std::rt::lang_start::h1a2b3c4d5e6f7a8b"),
            "std::rt::lang_start"
        );
        assert_eq!(
            short_name("main[d3d4cac1fdcf9ca]::with_const::<5usize>"),
            "main::with_const::<5>"
        );
        assert_eq!(
            short_name("my_app[1a2b]::sum::<-3i32, [u8; 32usize]>"),
            "my_app::sum::<-3, [u8; 32]>"
        );
    }

    #[test]
    fn short_names_keep_slices_and_names_with_digits() {
        for name in [
            "<[f32]>::len",
            "<&[u8] as std::io::Read>::read",
            "my_app::parse_u8",
            "my_app::main::{closure#0}",
            "my_app::sha256::digest",
        ] {
            assert_eq!(short_name(name), name);
        }
    }

    #[test]
    fn inlined_functions_get_no_address() {
        let text = "   0:        0x1030fe394 - std::backtrace_rs::backtrace::libunwind::trace
   1:        0x1030fe394 - <std::backtrace::Backtrace>::create
   2:        0x1030fe658 - <std::backtrace::Backtrace>::capture
";

        let addresses: Vec<_> = parse_std_backtrace(text, None)
            .iter()
            .map(|symbol| symbol.address)
            .collect();

        assert_eq!(addresses, [None, None, Some(0x1_030f_e658)]);
    }

    #[test]
    fn recursive_frames_keep_their_addresses() {
        let text = "   0:        0x1022270bb4 - __mh_execute_header
   1:        0x1022271284 - __mh_execute_header
   2:        0x1022271284 - __mh_execute_header
";

        let addresses: Vec<_> = parse_std_backtrace(text, None)
            .iter()
            .map(|symbol| symbol.address)
            .collect();

        assert_eq!(
            addresses,
            [
                Some(0x10_2227_0bb4),
                Some(0x10_2227_1284),
                Some(0x10_2227_1284)
            ]
        );
    }

    #[test]
    fn frames_without_symbols_keep_their_addresses() {
        let backtrace = Box::new(text_backtrace(
            "   0:        0x10222acd4 - <unknown>\n",
            None,
        ));

        let frames = backtrace.resolve(&located_frame("src/main.rs", 1)).frames;

        assert_eq!(frames[0].file, "<unknown>");
        assert_eq!(frames[0].instruction_addr, Some(0x1_0222_acd4));
    }

    #[test]
    fn the_line_at_address_zero_is_left_out() {
        let backtrace = Box::new(text_backtrace(
            "  22:     0xaaaabe508930 - my_app::main\n  23:                0x0 - <unknown>\n",
            None,
        ));

        let frames = backtrace.resolve(&located_frame("src/main.rs", 1)).frames;

        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].instruction_addr, Some(0xaaaa_be50_8930));
    }

    #[test]
    fn full_std_backtraces_have_short_names() {
        let text = format!("{:#}", std::backtrace::Backtrace::force_capture());
        let backtrace = Box::new(text_backtrace(&text, None));

        let frames = backtrace.resolve(&located_frame("src/lib.rs", 1)).frames;

        assert!(!frames.is_empty(), "{text}");
        for frame in frames {
            let name = format!(
                "{}::{}",
                frame.class.unwrap_or_default(),
                frame.method.unwrap_or_default()
            );
            assert!(!name.starts_with("std::backtrace"), "{name}");
            assert_eq!(short_name(&name), name);
        }
    }

    #[test]
    fn full_std_backtraces_have_the_functions_of_short_std_backtraces() {
        let backtrace = std::backtrace::Backtrace::force_capture();
        let current_dir = std::env::current_dir().ok();
        let functions = |text: &str| -> Vec<TextSymbol> {
            parse_std_backtrace(text, current_dir.as_deref())
                .into_iter()
                .map(|symbol| TextSymbol {
                    address: None,
                    ..symbol
                })
                .collect()
        };

        let short = functions(&format!("{backtrace}"));
        let full = functions(&format!("{backtrace:#}"));

        assert!(!short.is_empty(), "{backtrace}");
        // The short format skips the frames inside `force_capture`, when std finds them.
        let start = full.len().saturating_sub(short.len());
        assert_eq!(full[start..], short);
    }

    #[test]
    fn full_std_backtraces_send_addresses_in_debug_images() {
        let text = format!("{:#}", std::backtrace::Backtrace::force_capture());
        let backtrace = Box::new(text_backtrace(&text, None));

        let stack_trace = backtrace.resolve(&located_frame("src/lib.rs", 1));

        let addresses = instruction_addresses(&stack_trace.frames);
        assert!(!addresses.is_empty(), "{text}");
        for address in addresses {
            assert!(
                stack_trace
                    .debug_images
                    .iter()
                    .any(|image| { address.wrapping_sub(image.image_addr) < image.image_size }),
                "{address:#x} is in no image of {:#?}",
                stack_trace.debug_images
            );
        }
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
    #[expect(deprecated, reason = "the deprecated function still needs to work")]
    fn text_with_a_file_has_source_locations() {
        let text = "   0: my_app::load_config
             at ./src/main.rs:12:9
   1: main
";

        assert!(has_source_locations(text));
    }

    #[test]
    #[expect(deprecated, reason = "the deprecated function still needs to work")]
    fn text_of_a_stripped_binary_has_no_source_locations() {
        let text = "   0: __mh_execute_header
   1: __mh_execute_header
";

        assert!(!has_source_locations(text));
    }

    #[test]
    #[expect(deprecated, reason = "the deprecated function still needs to work")]
    fn a_location_above_the_first_function_is_not_a_source_location() {
        let text = "             at ./src/main.rs:12:9
   0: __mh_execute_header
";

        assert!(!has_source_locations(text));
    }

    #[test]
    fn only_the_top_of_the_stack_is_removed() {
        let text = "   0: flareapp::capture_and_send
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
    fn short_text_backtraces_have_no_addresses_or_debug_images() {
        let backtrace = Box::new(text_backtrace("   0: my_app::load_config\n", None));

        let stack_trace = backtrace.resolve(&located_frame("src/main.rs", 1));

        assert_eq!(stack_trace.frames[0].instruction_addr, None);
        assert_eq!(stack_trace.debug_images, Vec::new());
    }
}
