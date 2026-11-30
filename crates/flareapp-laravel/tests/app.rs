//! Runs a Laravel app with the Flare provider against a fake transport, and reads
//! what the Flare client sent.
//!
//! Installing the logger of Laravel sets the subscriber of the process. So this
//! file is its own test binary, with one test.

#![expect(
    clippy::indexing_slicing,
    reason = "a missing item in a report is a clear failure in a test"
)]

use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::console::Console;
use laravel::routing::Router;
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};
use serde_json::Value;

use flareapp_core::test_support::{FakeTransport, json_attribute, span_named, string_value};
use flareapp_core::{Config, OtlpProtocol};
use flareapp_laravel::{Flare, FlareServiceProvider};

/// Imports the orders.
#[derive(clap::Parser)]
#[command(name = "import")]
struct Import;

#[laravel::console::command]
impl Import {
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "Laravel commands are async"
    )]
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        console.info("Imported");

        Ok(())
    }
}

#[expect(clippy::panic, reason = "the route tests a panic")]
async fn broken_card_reader() -> &'static str {
    panic!("the card reader broke")
}

/// Returns the error report whose message is `message`.
#[expect(clippy::panic, reason = "a missing report fails the test")]
fn report<'a>(reports: &'a [Value], message: &str) -> &'a Value {
    reports
        .iter()
        .find(|report| report["message"] == message)
        .unwrap_or_else(|| panic!("no report with the message {message} in {reports:#?}"))
}

#[tokio::test]
async fn sends_the_errors_and_the_traces_of_a_laravel_app() {
    let transport = FakeTransport::default();
    let config = Config::new()
        .api_key("secret")
        .otlp_protocol(OtlpProtocol::HttpJson)
        .traces_sample_rate(1.0)
        .transport(transport.clone());

    let app = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_ENV", "staging"),
            // The `Flare` section reads this variable, and wins over `APP_ENV`.
            ("FLARE_ENVIRONMENT", "qa"),
            ("LOG_LEVEL", "warn"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
        ]))
        .with_providers(|providers| {
            providers.add(FlareServiceProvider::new(config));
        })
        .with_config(|config, _| {
            config.section_mut::<Flare>().send_logs = Some(tracing::Level::ERROR);
        })
        .with_routing(|routing, _| {
            routing.routes(|route: &mut Router| {
                route.get("/fail", async || {
                    Err::<String, _>(laravel::Error::msg("the refund gateway timed out"))
                });
                route.get("/report", async || {
                    laravel::report(std::io::Error::other("disk full"));
                    "reported"
                });
                route.get("/panic", broken_card_reader);
                route.get("/answer", async || {
                    let rows = laravel::db::query!("SELECT 42 AS answer").select().await?;

                    Ok::<_, laravel::Error>(format!("{} rows", rows.len()))
                });
            });
        })
        .with_commands(|commands, _| {
            commands.add::<Import>();
        })
        .create();
    let logs = app.init_logging().expect("the logger installs");

    app.get("/fail")
        .header("host", "localhost:8000")
        .await
        .assert_status(500);
    app.get("/report").await.assert_ok();
    app.get("/panic").await.assert_status(500);
    app.get("/answer").await.assert_ok();
    app.command("import").await.assert_successful();

    // Stopping the logger shuts the tracer provider down, which flushes Flare.
    drop(logs);
    flareapp_core::flush(Duration::from_secs(2));

    assert_reports(&transport.bodies("/v1/errors"));
    assert_spans(&transport.spans());
    // `send_logs` of the section sends the error lines that Laravel logs.
    assert_ne!(transport.log_records(), Vec::<Value>::new());
}

#[test]
fn an_invalid_flare_variable_stops_the_app() {
    let created = Application::configure()
        .replace_env(Env::from_iter([
            ("APP_ENV", "staging"),
            ("FLARE_DEBUG", "maybe"),
        ]))
        .with_providers(|providers| {
            providers.add(FlareServiceProvider::new(Config::new()));
        })
        .try_create();

    let error = created.err().map(|error| error.to_string());
    assert!(
        error
            .as_deref()
            .is_some_and(|error| error.contains("FLARE_DEBUG")),
        "{error:?}"
    );
}

/// Returns `true` when a frame of `report` is in this file. With `RUST_BACKTRACE`
/// on, a report has the whole stack trace of the error, and the first frames are
/// not in this file.
fn has_frame_of_this_file(report: &Value) -> bool {
    report["stacktrace"].as_array().is_some_and(|frames| {
        frames.iter().any(|frame| {
            frame["file"]
                .as_str()
                .is_some_and(|file| file.ends_with("tests/app.rs"))
        })
    })
}

/// Returns `true` when the standard library captures stack traces:
/// `RUST_LIB_BACKTRACE` decides, and `RUST_BACKTRACE` decides without that
/// variable.
fn stack_traces_are_on() -> bool {
    std::env::var("RUST_LIB_BACKTRACE")
        .or_else(|_| std::env::var("RUST_BACKTRACE"))
        .is_ok_and(|value| value != "0")
}

/// Checks the reports of the failed request, the call of `laravel::report()`
/// and the panic.
fn assert_reports(reports: &[Value]) {
    assert_eq!(reports.len(), 3, "{reports:#?}");

    let failed = report(reports, "the refund gateway timed out");
    assert_eq!(failed["exceptionClass"], "laravel::error::Message");
    assert_eq!(failed["handled"], false);
    assert!(has_frame_of_this_file(failed), "{failed:#?}");
    // Laravel captures the stack trace of an error only when stack traces are on.
    let frames = failed["stacktrace"].as_array().map_or(0, Vec::len);
    if stack_traces_are_on() {
        assert!(frames > 1, "{failed:#?}");
    } else {
        assert_eq!(frames, 1, "{failed:#?}");
    }
    assert_eq!(
        failed["attributes"]["url.full"], "http://localhost:8000/fail",
        "{failed:#?}"
    );
    assert!(failed["attributes"]["http.request.headers"].is_object());
    assert_eq!(failed["attributes"]["deployment.environment.name"], "qa");

    let reported = report(reports, "disk full");
    assert_eq!(reported["handled"], true, "{reported:#?}");
    assert!(
        reported["exceptionClass"]
            .as_str()
            .is_some_and(|class| class.ends_with("io::error::Error")),
        "{reported:#?}"
    );

    let panic = report(reports, "the card reader broke");
    assert_eq!(panic["exceptionClass"], "Panic");
    assert_eq!(panic["handled"], false);
    assert!(
        panic["stacktrace"][0]["file"]
            .as_str()
            .is_some_and(|file| file.ends_with("tests/app.rs")),
        "{panic:#?}"
    );
}

/// Checks the span of a request, of a query and of a command.
fn assert_spans(spans: &[Value]) {
    let request = span_named(spans, "GET /fail");
    assert_eq!(
        json_attribute(request, "flare.span_type"),
        Some(&string_value("request"))
    );
    assert_eq!(
        json_attribute(request, "url.full"),
        Some(&string_value("http://localhost:8000/fail"))
    );
    assert_eq!(
        json_attribute(request, "flare.entry_point.handler.type"),
        Some(&string_value("laravel_route"))
    );

    // Laravel replaces the literals of the SQL with `?`, and names the span after
    // the operation, because the query reads no table.
    let query = span_named(spans, "SELECT");
    let answer = span_named(spans, "GET /answer");
    assert_eq!(query["parentSpanId"], answer["spanId"]);
    assert_eq!(
        json_attribute(query, "flare.span_type"),
        Some(&string_value("query"))
    );
    assert_eq!(
        json_attribute(query, "db.system.name"),
        Some(&string_value("sqlite"))
    );
    assert_eq!(
        json_attribute(query, "db.query.text"),
        Some(&string_value("SELECT ? AS answer"))
    );

    let command = span_named(spans, "import");
    assert_eq!(
        json_attribute(command, "flare.span_type"),
        Some(&string_value("command"))
    );
    assert_eq!(
        json_attribute(command, "flare.entry_point.handler.type"),
        Some(&string_value("laravel_command"))
    );
}
