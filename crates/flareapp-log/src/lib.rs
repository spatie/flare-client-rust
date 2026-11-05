//! Sends records of the `log` crate to Flare: as OTLP logs, as breadcrumbs on error
//! reports, and optionally as error reports.
//!
//! # `log` or `tracing`?
//!
//! Rust has two logging libraries, and most applications end up with both:
//!
//! - **`log`** is the original, from 2014. It is only an interface, like PSR-3 in
//!   PHP: libraries call `log::info!(…)`, and the application picks an
//!   implementation like `env_logger`. A log line is a level, a message and a
//!   target.
//! - **`tracing`** is newer, from the tokio team. Its events are log lines with
//!   typed fields, and it has spans: a stretch of time with a start and an end,
//!   like "handling request 42". Spans tell you which log line belongs to which
//!   request in async code, and they are what traces are made of.
//!
//! An application has both because each dependency picked one: axum and tower log
//! with `tracing`, ureq and rustls log with `log`. `.init()` of `tracing-subscriber`
//! turns `log` records into `tracing` events, when its default `tracing-log`
//! feature is on.
//!
//! So:
//!
//! - **Your app uses `tracing`**: use `flareapp-tracing` instead of this crate. It
//!   also gets the `log` records of your dependencies, and it is the only way to
//!   send traces.
//! - **Your app only uses `log`**, for example a CLI tool with `env_logger`: use
//!   this crate.
//!
//! # Usage
//!
//! `log` allows one global logger. When your app already has one, [`Logger`]
//! wraps it and passes every record on:
//!
//! ```no_run
//! # #[derive(Debug)] struct EnvLogger;
//! # impl log::Log for EnvLogger {
//! #     fn enabled(&self, _: &log::Metadata<'_>) -> bool { true }
//! #     fn log(&self, _: &log::Record<'_>) {}
//! #     fn flush(&self) {}
//! # }
//! # let env_logger = EnvLogger;
//! flareapp_log::Logger::new()
//!     .forward_to(env_logger)
//!     .send_logs(log::Level::Info)
//!     .install()
//!     .expect("no other logger is installed");
//! ```
//!
//! By default the logger only collects breadcrumbs: records at INFO or above are
//! kept in the current scope, and the next error report shows them on its
//! timeline.

use std::fmt;

use log::{Level, LevelFilter, Log, Metadata, Record, SetLoggerError};

use flareapp_core::{Level as FlareLevel, LogLine};
use flareapp_otlp::{KeyValue, Severity};

/// A `log` logger that sends records to Flare, and can pass them on to another
/// logger with [`Logger::forward_to`].
#[must_use]
pub struct Logger {
    destination: Option<Box<dyn Log>>,
    send_logs: Option<Level>,
    breadcrumbs: Option<Level>,
    report_errors: bool,
}

impl Logger {
    /// Creates a logger that only collects breadcrumbs at INFO or above.
    pub fn new() -> Self {
        Self {
            destination: None,
            send_logs: None,
            breadcrumbs: Some(Level::Info),
            report_errors: false,
        }
    }

    /// Passes every record on to `logger` too, like `env_logger`.
    pub fn forward_to<L: Log + 'static>(mut self, logger: L) -> Self {
        self.destination = Some(Box::new(logger));
        self
    }

    /// Sends records at `level` or more serious to Flare as OTLP logs. Off by
    /// default, because logs use your Flare log quota.
    pub fn send_logs(mut self, level: Level) -> Self {
        self.send_logs = Some(level);
        self
    }

    /// Keeps records at `level` or more serious as breadcrumbs for error reports.
    /// The default is INFO. `None` turns breadcrumbs off.
    pub fn breadcrumbs(mut self, level: Option<Level>) -> Self {
        self.breadcrumbs = level;
        self
    }

    /// Also sends `error!` records as error reports, like
    /// `flareapp::report_message`. Off by default, because reports use your Flare
    /// error quota.
    pub fn report_errors(mut self, report_errors: bool) -> Self {
        self.report_errors = report_errors;
        self
    }

    /// Installs this logger as the global `log` logger.
    ///
    /// With a destination logger, every level is let through, because the
    /// destination decides what it prints. Without one, only the levels Flare
    /// needs are let through.
    ///
    /// # Errors
    ///
    /// Returns an error when another global logger is already installed.
    pub fn install(self) -> Result<(), SetLoggerError> {
        let max_level = self.max_level();
        log::set_boxed_logger(Box::new(self))?;
        log::set_max_level(max_level);
        Ok(())
    }

    /// Returns the most detailed level this logger needs. The `log` macros skip
    /// records above it before they reach the logger.
    fn max_level(&self) -> LevelFilter {
        if self.destination.is_some() {
            return LevelFilter::Trace;
        }

        // In `log`, a more detailed level is a bigger value, so `max` picks it.
        [
            self.send_logs,
            self.breadcrumbs,
            self.report_errors.then_some(Level::Error),
        ]
        .into_iter()
        .flatten()
        .max()
        .map_or(LevelFilter::Off, |level| level.to_level_filter())
    }

    fn capture(&self, record: &Record<'_>) {
        let level = record.level();
        let send_log = wanted(level, self.send_logs);
        let breadcrumb = wanted(level, self.breadcrumbs);
        let report = self.report_errors && level == Level::Error;

        if !(send_log || breadcrumb || report) {
            return;
        }

        // The worker thread's HTTP client logs too. Capturing that would loop.
        if flareapp_core::is_worker_thread() {
            return;
        }

        let Some(client) = flareapp_core::current() else {
            return;
        };

        let line = LogLine {
            message: record.args().to_string(),
            level: flare_level(level),
            severity: severity(level),
            fields: vec![KeyValue::new("log.target", record.target().to_owned())],
            file: record.file().map(str::to_owned),
            line: record.line(),
        };

        if send_log {
            client.send_log(line.to_log_record());
        }
        // Report first, so the report's timeline shows what happened before.
        if report {
            client.send_report(line.to_report());
        }
        if breadcrumb {
            line.record_breadcrumb();
        }
    }
}

/// Whether a record at `level` is as serious as `minimum`, or more serious.
/// `None` means the feature is off.
fn wanted(level: Level, minimum: Option<Level>) -> bool {
    // In `log`, a more serious level is a smaller value: Error < Warn < Info.
    minimum.is_some_and(|minimum| level <= minimum)
}

impl Default for Logger {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Logger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Logger")
            .field("forwards", &self.destination.is_some())
            .field("send_logs", &self.send_logs)
            .field("breadcrumbs", &self.breadcrumbs)
            .field("report_errors", &self.report_errors)
            .finish()
    }
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        let level = metadata.level();

        self.destination
            .as_ref()
            .is_some_and(|destination| destination.enabled(metadata))
            || wanted(level, self.send_logs)
            || wanted(level, self.breadcrumbs)
            || (self.report_errors && level == Level::Error)
    }

    fn log(&self, record: &Record<'_>) {
        if let Some(destination) = &self.destination
            && destination.enabled(record.metadata())
        {
            destination.log(record);
        }

        self.capture(record);
    }

    fn flush(&self) {
        if let Some(destination) = &self.destination {
            destination.flush();
        }
    }
}

fn severity(level: Level) -> Severity {
    match level {
        Level::Trace => Severity::Trace,
        Level::Debug => Severity::Debug,
        Level::Info => Severity::Info,
        Level::Warn => Severity::Warn,
        Level::Error => Severity::Error,
    }
}

/// Flare has no trace level, so TRACE becomes debug.
fn flare_level(level: Level) -> FlareLevel {
    match level {
        Level::Trace | Level::Debug => FlareLevel::Debug,
        Level::Info => FlareLevel::Info,
        Level::Warn => FlareLevel::Warning,
        Level::Error => FlareLevel::Error,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::time::Duration;

    use serde_json::{Value, json};

    use flareapp_core::{Config, Request, Response, Transport, TransportError};

    use super::*;

    /// The tests share the global Flare client, so they run one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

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

    impl Recorder {
        fn bodies(&self, path: &str) -> Vec<Value> {
            self.requests
                .lock()
                .unwrap()
                .iter()
                .filter(|request| request.url.ends_with(path))
                .map(|request| serde_json::from_slice(&request.body).unwrap())
                .collect()
        }
    }

    /// A destination logger that counts the records it gets.
    #[derive(Debug, Clone, Default)]
    struct Counter {
        count: Arc<Mutex<usize>>,
    }

    impl Log for Counter {
        fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
            true
        }

        fn log(&self, _record: &Record<'_>) {
            *self.count.lock().unwrap() += 1;
        }

        fn flush(&self) {}
    }

    fn log(logger: &Logger, level: Level, message: &str) {
        logger.log(
            &Record::builder()
                .level(level)
                .target("my_app::checkout")
                .file(Some("src/checkout.rs"))
                .line(Some(12))
                .args(format_args!("{message}"))
                .build(),
        );
    }

    /// Starts Flare with a recording transport and runs `work` in its own scope.
    fn run<W: FnOnce()>(work: W) -> Recorder {
        let _serial: MutexGuard<'_, ()> = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let recorder = Recorder::default();
        let flare =
            flareapp_core::init(Config::new().api_key("secret").transport(recorder.clone()));

        flareapp_core::with_scope(|_| {}, work);

        flareapp_core::flush(Duration::from_secs(2));
        drop(flare);
        recorder
    }

    #[test]
    fn passes_records_on_to_the_destination() {
        let counter = Counter::default();
        let logger = Logger::new().forward_to(counter.clone());

        run(|| log(&logger, Level::Debug, "hello"));

        assert_eq!(*counter.count.lock().unwrap(), 1);
    }

    #[test]
    fn sends_logs_from_the_chosen_level() {
        let logger = Logger::new().send_logs(Level::Info);

        let recorder = run(|| {
            log(&logger, Level::Debug, "too detailed");
            log(&logger, Level::Warn, "payment slow");
        });

        let bodies = recorder.bodies("/v1/logs");
        let records = bodies[0]["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
            .as_array()
            .unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["body"], json!({ "stringValue": "payment slow" }));
        assert_eq!(records[0]["severityNumber"], 13);
        assert_eq!(
            records[0]["attributes"][0],
            json!({ "key": "log.target", "value": { "stringValue": "my_app::checkout" } })
        );
    }

    #[test]
    fn error_reports_show_recent_records_as_breadcrumbs() {
        let logger = Logger::new().report_errors(true);

        let recorder = run(|| {
            log(&logger, Level::Info, "checkout started");
            log(&logger, Level::Error, "payment failed");
        });

        let reports = recorder.bodies("/v1/errors");
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0]["message"], "payment failed");
        assert_eq!(reports[0]["stacktrace"][0]["file"], "src/checkout.rs");

        let messages: Vec<&Value> = reports[0]["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| &event["attributes"]["log.message"])
            .collect();
        assert_eq!(messages, [&json!("checkout started")]);
    }

    #[test]
    fn lets_every_level_through_to_a_destination() {
        let logger = Logger::new().forward_to(Counter::default());

        assert_eq!(logger.max_level(), LevelFilter::Trace);
    }

    #[test]
    fn lets_the_most_detailed_flare_level_through() {
        let logger = Logger::new()
            .send_logs(Level::Warn)
            .breadcrumbs(Some(Level::Debug));

        assert_eq!(logger.max_level(), LevelFilter::Debug);
    }

    #[test]
    fn lets_only_errors_through_when_only_reporting_errors() {
        let logger = Logger::new().breadcrumbs(None).report_errors(true);

        assert_eq!(logger.max_level(), LevelFilter::Error);
    }

    #[test]
    fn lets_nothing_through_when_everything_is_off() {
        let logger = Logger::new().breadcrumbs(None);

        assert_eq!(logger.max_level(), LevelFilter::Off);
    }

    #[test]
    fn is_enabled_for_the_levels_it_needs() {
        let logger = Logger::new().send_logs(Level::Warn).breadcrumbs(None);
        let metadata = |level| Metadata::builder().level(level).build();

        assert!(logger.enabled(&metadata(Level::Error)));
        assert!(logger.enabled(&metadata(Level::Warn)));
        assert!(!logger.enabled(&metadata(Level::Info)));
    }
}
