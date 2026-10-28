//! Sends `tracing` events to Flare: as OTLP logs, as breadcrumbs on error reports,
//! and optionally as error reports.
//!
//! ```no_run
//! use tracing_subscriber::prelude::*;
//!
//! tracing_subscriber::registry()
//!     .with(flareapp_tracing::layer().send_logs(tracing::Level::INFO))
//!     .init();
//! ```
//!
//! By default the layer only collects breadcrumbs: log lines at INFO or above are
//! kept in the current scope, and the next error report shows them on its
//! timeline. Sending logs uses your Flare log quota, so you turn it on with
//! [`FlareLayer::send_logs`].
//!
//! Applications that use `tracing` also get the log lines of dependencies that use
//! the `log` crate: `tracing-subscriber` turns them into `tracing` events by
//! default.

use std::borrow::Cow;
use std::error::Error;
use std::fmt;

use flareapp_core::{Level as FlareLevel, LogLine, u64_field};
use flareapp_otlp::{AnyValue, KeyValue, Severity};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::{Context, Layer};

/// Creates the Flare layer. Add it to your `tracing_subscriber` registry.
pub fn layer() -> FlareLayer {
    FlareLayer {
        send_logs: None,
        breadcrumbs: Some(Level::INFO),
        report_errors: false,
    }
}

/// A `tracing_subscriber` layer that sends events to Flare. Create it with
/// [`layer`].
#[derive(Debug, Clone)]
#[must_use]
pub struct FlareLayer {
    send_logs: Option<Level>,
    breadcrumbs: Option<Level>,
    report_errors: bool,
}

impl FlareLayer {
    /// Sends events at `level` or more serious to Flare as OTLP logs. Off by
    /// default, because logs use your Flare log quota.
    pub fn send_logs(mut self, level: Level) -> Self {
        self.send_logs = Some(level);
        self
    }

    /// Keeps events at `level` or more serious as breadcrumbs for error reports.
    /// The default is INFO. `None` turns breadcrumbs off.
    pub fn breadcrumbs(mut self, level: Option<Level>) -> Self {
        self.breadcrumbs = level;
        self
    }

    /// Also sends `error!` events as error reports, like
    /// `flareapp::report_message`. Off by default, because reports use your Flare
    /// error quota.
    pub fn report_errors(mut self, report_errors: bool) -> Self {
        self.report_errors = report_errors;
        self
    }
}

impl<S: Subscriber> Layer<S> for FlareLayer {
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        // The worker thread's HTTP client logs too. Capturing that would loop.
        if flareapp_core::is_worker_thread() {
            return;
        }

        let metadata = event.metadata();
        let level = *metadata.level();
        // In `tracing`, a more serious level is a smaller value: ERROR < WARN < INFO.
        let send_log = self.send_logs.is_some_and(|minimum| level <= minimum);
        let breadcrumb = self.breadcrumbs.is_some_and(|minimum| level <= minimum);
        let report = self.report_errors && level == Level::ERROR;

        if !(send_log || breadcrumb || report) {
            return;
        }

        let Some(client) = flareapp_core::current() else {
            return;
        };

        let mut fields = Fields::default();
        event.record(&mut fields);
        fields.values.push(KeyValue::new(
            "tracing.target",
            metadata.target().to_owned(),
        ));

        let line = LogLine {
            message: fields.message.unwrap_or_default(),
            level: flare_level(level),
            severity: severity(level),
            fields: fields.values,
            file: metadata.file().map(str::to_owned),
            line: metadata.line(),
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

/// Collects the fields of an event: the `message` field, and all others as typed
/// attributes.
#[derive(Default)]
struct Fields {
    message: Option<String>,
    values: Vec<KeyValue>,
}

impl Fields {
    fn push(&mut self, field: &Field, value: AnyValue) {
        if field.name() == "message" {
            self.message = Some(match value {
                AnyValue::String(text) => text,
                other => format!("{other:?}"),
            });
        } else {
            self.values.push(KeyValue::new(field.name(), value));
        }
    }
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.push(field, AnyValue::String(value.to_owned()));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.push(field, AnyValue::Int(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        let attribute = u64_field(Cow::Borrowed(field.name()), value);
        self.push(field, attribute.value);
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.push(field, AnyValue::from(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.push(field, AnyValue::Bool(value));
    }

    fn record_error(&mut self, field: &Field, value: &(dyn Error + 'static)) {
        self.push(field, AnyValue::String(value.to_string()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.push(field, AnyValue::String(format!("{value:?}")));
    }
}

fn severity(level: Level) -> Severity {
    match level {
        Level::TRACE => Severity::Trace,
        Level::DEBUG => Severity::Debug,
        Level::INFO => Severity::Info,
        Level::WARN => Severity::Warn,
        Level::ERROR => Severity::Error,
    }
}

/// Flare has no trace level, so TRACE becomes debug.
fn flare_level(level: Level) -> FlareLevel {
    match level {
        Level::TRACE | Level::DEBUG => FlareLevel::Debug,
        Level::INFO => FlareLevel::Info,
        Level::WARN => FlareLevel::Warning,
        Level::ERROR => FlareLevel::Error,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::time::Duration;

    use flareapp_core::{Config, Request, Response, Transport, TransportError};
    use serde_json::{Value, json};
    use tracing_subscriber::prelude::*;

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

    /// Starts Flare with a recording transport and runs `work` with `layer`.
    fn run<W: FnOnce()>(layer: FlareLayer, work: W) -> Recorder {
        let _serial: MutexGuard<'_, ()> = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let recorder = Recorder::default();
        let flare =
            flareapp_core::init(Config::new().api_key("secret").transport(recorder.clone()));

        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, || {
            flareapp_core::with_scope(|_| {}, work);
        });

        flareapp_core::flush(Duration::from_secs(2));
        drop(flare);
        recorder
    }

    fn log_records(recorder: &Recorder) -> Vec<Value> {
        recorder
            .bodies("/v1/logs")
            .iter()
            .flat_map(|body| {
                body["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .collect()
    }

    fn attribute<'a>(record: &'a Value, key: &str) -> Option<&'a Value> {
        record["attributes"]
            .as_array()?
            .iter()
            .find(|attribute| attribute["key"] == key)
            .map(|attribute| &attribute["value"])
    }

    #[test]
    fn sends_no_logs_by_default() {
        let recorder = run(layer(), || tracing::info!("order placed"));

        assert_eq!(log_records(&recorder), Vec::<Value>::new());
    }

    #[test]
    fn sends_logs_from_the_chosen_level() {
        let recorder = run(layer().send_logs(Level::INFO), || {
            tracing::debug!("too detailed");
            tracing::info!(order_id = 7, paid = true, total = 9.5, "order placed");
            tracing::warn!(user = ?Some("ada"), "slow checkout");
        });

        let records = log_records(&recorder);
        assert_eq!(records.len(), 2);

        let placed = &records[0];
        assert_eq!(placed["body"], json!({ "stringValue": "order placed" }));
        assert_eq!(placed["severityNumber"], 9);
        assert_eq!(placed["severityText"], "INFO");
        assert_eq!(
            attribute(placed, "order_id"),
            Some(&json!({ "intValue": 7 }))
        );
        assert_eq!(
            attribute(placed, "paid"),
            Some(&json!({ "boolValue": true }))
        );
        assert_eq!(
            attribute(placed, "total"),
            Some(&json!({ "doubleValue": 9.5 }))
        );
        assert_eq!(
            attribute(placed, "tracing.target"),
            Some(&json!({ "stringValue": "flareapp_tracing::tests" }))
        );
        assert!(attribute(placed, "code.file.path").is_some());
        assert!(attribute(placed, "code.line.number").is_some());

        assert_eq!(records[1]["severityNumber"], 13);
        assert_eq!(
            attribute(&records[1], "user"),
            Some(&json!({ "stringValue": "Some(\"ada\")" }))
        );
    }

    #[test]
    fn error_reports_show_recent_events_as_breadcrumbs() {
        let recorder = run(layer(), || {
            tracing::debug!("not a breadcrumb");
            tracing::info!(order_id = 7, "checkout started");
            tracing::warn!("payment slow");
            let client = flareapp_core::current().unwrap();
            client.send_report(flareapp_core::Report::new(
                "my_app::Failed",
                "failed",
                std::panic::Location::caller(),
            ));
        });

        let reports = recorder.bodies("/v1/errors");
        let events = reports[0]["events"].as_array().unwrap();
        let messages: Vec<&Value> = events
            .iter()
            .map(|event| &event["attributes"]["log.message"])
            .collect();

        assert_eq!(
            messages,
            [&json!("checkout started"), &json!("payment slow")]
        );
        assert_eq!(events[0]["type"], "php_log");
        assert_eq!(events[0]["attributes"]["log.level"], "info");
        assert_eq!(events[0]["attributes"]["log.context"]["order_id"], 7);
        assert_eq!(events[1]["attributes"]["log.level"], "warning");
    }

    #[test]
    fn reports_error_events_when_asked() {
        let recorder = run(layer().report_errors(true), || {
            tracing::error!(order_id = 7, "payment failed");
        });

        let reports = recorder.bodies("/v1/errors");
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0]["exceptionClass"], "Log");
        assert_eq!(reports[0]["message"], "payment failed");
        assert_eq!(reports[0]["level"], "error");
        assert!(
            reports[0]["stacktrace"][0]["file"]
                .as_str()
                .unwrap()
                .ends_with("lib.rs")
        );
        assert_eq!(
            reports[0]["attributes"]["context.custom"]["log"]["order_id"],
            7
        );
    }

    #[test]
    fn maps_levels() {
        assert_eq!(severity(Level::TRACE), Severity::Trace);
        assert_eq!(severity(Level::ERROR), Severity::Error);
        assert_eq!(flare_level(Level::TRACE), FlareLevel::Debug);
        assert_eq!(flare_level(Level::WARN), FlareLevel::Warning);
    }
}
