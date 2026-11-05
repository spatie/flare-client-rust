//! Reports the error that `main` returned. Used by `#[flareapp::main]`.
//!
//! Rust only promises `Debug` for the error type of `main`, but most errors have
//! more to offer. The macro calls `.report()` on `&&&MainError(error)`, and Rust's
//! method lookup picks the first [`ReportMainError`] implementation that fits the
//! error type:
//!
//! 1. `Box<dyn Error>` and `anyhow::Error`, which don't implement `Error`
//!    themselves.
//! 2. Any type that implements `Error`.
//! 3. Any other type, with its `Debug` text as the message.
//!
//! Each step is implemented for one less `&` than the step before. Rust tries the
//! receiver with all three `&` first, then removes one at a time, so the most
//! specific step that applies wins. This is known as "autoref specialization".

use std::error::Error;
use std::fmt::Debug;

use flareapp_core::{Report, erased_exception_class};

/// The error that `main` returned.
#[derive(Debug)]
pub struct MainError<'a, E: ?Sized>(pub &'a E);

/// Reports the error that `main` returned, in the best way its type allows.
pub trait ReportMainError {
    /// Reports the error.
    fn report(&self);
}

// Step 1: error types that don't implement `Error`, but hold one.
impl ReportMainError for &&MainError<'_, Box<dyn Error>> {
    #[track_caller]
    fn report(&self) {
        report_boxed(self.0.as_ref());
    }
}

impl ReportMainError for &&MainError<'_, Box<dyn Error + Send + Sync>> {
    #[track_caller]
    fn report(&self) {
        report_boxed(self.0.as_ref());
    }
}

#[cfg(feature = "anyhow")]
impl ReportMainError for &&MainError<'_, anyhow::Error> {
    #[track_caller]
    fn report(&self) {
        flareapp_anyhow::report(self.0);
    }
}

/// Reports a boxed error. Its type is hidden, so the class comes from
/// [`erased_exception_class`].
#[track_caller]
fn report_boxed(error: &(dyn Error + 'static)) {
    crate::report_error_with(error, |report| {
        if let Some(class) = erased_exception_class(error) {
            report.set_exception_class(class);
        }
    });
}

// Step 2: types that implement `Error`.
impl<E: Error + ?Sized> ReportMainError for &MainError<'_, E> {
    #[track_caller]
    fn report(&self) {
        crate::report_error(self.0);
    }
}

// Step 3: any other type, which `main` requires to implement `Debug`.
impl<E: Debug + ?Sized> ReportMainError for MainError<'_, E> {
    #[track_caller]
    fn report(&self) {
        crate::report_with_frames(
            |location| {
                Report::new(
                    std::any::type_name::<E>(),
                    format!("{:?}", self.0),
                    location,
                )
            },
            |_| {},
        );
    }
}

/// Reports the error that `main` returned. Used by `#[flareapp::main]`.
#[doc(hidden)]
#[macro_export]
macro_rules! __report_main_error {
    ($error:expr) => {{
        use $crate::__private::ReportMainError as _;
        (&&&$crate::__private::MainError($error)).report();
    }};
}

#[cfg(test)]
#[cfg(feature = "macros")]
mod tests {
    use std::error::Error;
    use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

    use serde_json::Value;

    use flareapp_core::{Config, Request, Response, Transport, TransportError};

    /// The tests share the global Flare client, so they run one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    static RECORDER: LazyLock<Recorder> = LazyLock::new(Recorder::default);

    #[derive(Debug, Clone, Default)]
    struct Recorder {
        requests: Arc<Mutex<Vec<Request>>>,
    }

    impl Transport for Recorder {
        fn send(&self, request: &Request) -> Result<Response, TransportError> {
            self.requests.lock().unwrap().push(request.clone());
            Ok(Response::new(201))
        }
    }

    fn test_config() -> Config {
        Config::new().api_key("secret").transport(RECORDER.clone())
    }

    /// Runs `main`, then returns the reports it sent.
    fn reports_of<T, F: FnOnce() -> T>(main: F) -> Vec<Value> {
        let _serial: MutexGuard<'_, ()> = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        RECORDER.requests.lock().unwrap().clear();

        main();

        RECORDER
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.url.ends_with("/v1/errors"))
            .map(|request| serde_json::from_slice(&request.body).unwrap())
            .collect()
    }

    /// The tests live in the `flareapp` crate, so their own frames are removed
    /// too. What matters is that no frame of the reporting code is left.
    fn assert_no_reporting_frames(frames: &Value) {
        for frame in frames.as_array().unwrap() {
            let method = frame["method"].as_str().unwrap_or_default();
            assert!(
                !method.starts_with("report"),
                "reporting frame left in the stack trace: {method}"
            );
        }
    }

    #[derive(Debug)]
    #[expect(dead_code, reason = "the code is only read through `Debug`")]
    struct ExitCode(u8);

    #[test]
    fn reports_a_std_error_returned_from_main() {
        #[crate::main(crate = "crate", config = test_config)]
        fn main() -> Result<(), std::io::Error> {
            Err(std::io::Error::other("disk full"))
        }

        let reports = reports_of(main);

        assert_eq!(reports.len(), 1);
        assert!(
            reports[0]["exceptionClass"]
                .as_str()
                .unwrap()
                .ends_with("io::error::Error")
        );
        assert_eq!(reports[0]["message"], "disk full");
    }

    #[test]
    fn reports_a_boxed_error_returned_from_main() {
        #[crate::main(crate = "crate", config = test_config)]
        fn main() -> Result<(), Box<dyn Error>> {
            Err(std::io::Error::other("disk full"))?;
            Ok(())
        }

        let reports = reports_of(main);

        assert!(
            reports[0]["exceptionClass"]
                .as_str()
                .unwrap()
                .ends_with("io::error::Error")
        );
    }

    #[test]
    fn reports_the_debug_text_of_other_error_types() {
        #[crate::main(crate = "crate", config = test_config)]
        fn main() -> Result<(), ExitCode> {
            Err(ExitCode(3))
        }

        let reports = reports_of(main);

        assert!(
            reports[0]["exceptionClass"]
                .as_str()
                .unwrap()
                .ends_with("ExitCode")
        );
        assert_eq!(reports[0]["message"], "ExitCode(3)");
    }

    #[test]
    fn the_stack_trace_starts_at_the_main_attribute() {
        let attribute_line = line!() + 1;
        #[crate::main(crate = "crate", config = test_config)]
        fn main() -> Result<(), ExitCode> {
            Err(ExitCode(3))
        }

        let reports = reports_of(main);
        let frames = &reports[0]["stacktrace"];

        assert_eq!(frames[0]["lineNumber"], attribute_line);
        assert_no_reporting_frames(frames);
    }

    #[test]
    fn the_stack_trace_of_a_boxed_error_starts_at_the_main_attribute() {
        let attribute_line = line!() + 1;
        #[crate::main(crate = "crate", config = test_config)]
        fn main() -> Result<(), Box<dyn Error>> {
            Err(std::io::Error::other("disk full"))?;
            Ok(())
        }

        let reports = reports_of(main);
        let frames = &reports[0]["stacktrace"];

        assert_eq!(frames[0]["lineNumber"], attribute_line);
        assert_no_reporting_frames(frames);
    }

    #[test]
    fn sends_nothing_when_main_succeeds() {
        #[crate::main(crate = "crate", config = test_config)]
        fn main() -> Result<(), std::io::Error> {
            Ok(())
        }

        assert_eq!(reports_of(main), Vec::<Value>::new());
    }

    #[test]
    fn keeps_flare_running_for_a_main_without_a_return_type() {
        #[crate::main(crate = "crate", config = test_config, environment = "testing")]
        fn main() {
            crate::report_message("still running", crate::Level::Info);
        }

        let reports = reports_of(main);

        assert_eq!(reports[0]["message"], "still running");
        assert_eq!(reports[0]["attributes"]["service.stage"], "testing");
    }
}
