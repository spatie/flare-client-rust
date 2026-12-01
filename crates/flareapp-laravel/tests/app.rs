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

/// A job that the `/dispatch` route queues.
#[derive(Debug, laravel::queue::Queueable)]
struct Thumbnail;

#[laravel::queue::job]
impl Thumbnail {
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "Laravel jobs are async"
    )]
    async fn handle(self) -> laravel::Result<()> {
        tracing::info!("made the thumbnail");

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
            // The job of `/dispatch` runs right away, in the request.
            ("QUEUE_CONNECTION", "sync"),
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
            routing.api(|route: &mut Router| {
                route.get("/orders", async || "no orders");
                route.get("/dispatch", async || {
                    Thumbnail.dispatch().await?;

                    Ok::<_, laravel::Error>("dispatched")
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
    app.get("/api/orders").await.assert_ok();
    app.get("/api/dispatch").await.assert_ok();
    app.command("import").await.assert_successful();

    // Stopping the logger shuts the tracer provider down, which flushes Flare.
    drop(logs);
    flareapp_core::flush(Duration::from_secs(2));

    assert_reports(&transport.bodies("/v1/errors"));
    assert_spans(&transport.spans());
    assert_scopes(&transport.bodies("/v1/traces"));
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

/// Checks the span of a request, of a query, of a command and of a job.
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

    assert_phases(spans);
    assert_command(spans);
    assert_job(spans);
}

/// The attributes that only the Flare backend gives to a command span or a job
/// span of Laravel.
const MAPPED_BY_FLARE: [&str; 8] = [
    "process.command",
    "laravel.job.name",
    "laravel.job.class",
    "laravel.job.uuid",
    "laravel.job.queue.name",
    "laravel.job.queue.connection_name",
    "laravel.job.attempts",
    "laravel.job.success",
];

/// Checks that `span` has none of the attributes that the Flare backend adds.
/// A command span that starts a trace still gets the entry point of the process,
/// with a handler type like `rust_binary`.
fn assert_not_mapped(span: &Value) {
    for key in MAPPED_BY_FLARE {
        assert_eq!(json_attribute(span, key), None, "{key} in {span:#?}");
    }
    let handler_type = json_attribute(span, "flare.entry_point.handler.type")
        .and_then(|value| value["stringValue"].as_str());
    assert!(
        !handler_type.is_some_and(|handler_type| handler_type.starts_with("laravel_")),
        "{span:#?}"
    );
    assert_ne!(
        json_attribute(span, "flare.span_type"),
        Some(&string_value("command"))
    );
    assert_ne!(
        json_attribute(span, "flare.span_type"),
        Some(&string_value("job"))
    );
}

/// Checks that the command span goes out as Laravel recorded the span.
fn assert_command(spans: &[Value]) {
    let command = span_named(spans, "import");
    assert_eq!(
        json_attribute(command, "target"),
        Some(&string_value("laravel::console"))
    );
    assert_eq!(
        json_attribute(command, "command"),
        Some(&string_value("import"))
    );
    assert_not_mapped(command);
}

/// Checks the span of the job that `/api/dispatch` queued. The span goes out as
/// Laravel recorded the span.
#[expect(clippy::panic, reason = "a missing job span fails the test")]
fn assert_job(spans: &[Value]) {
    let job = spans
        .iter()
        .find(|span| json_attribute(span, "target") == Some(&string_value("laravel::queue")))
        .unwrap_or_else(|| panic!("no job span in {spans:#?}"));
    // The kind `consumer`.
    assert_eq!(job["kind"], 5);
    let name = json_attribute(job, "job")
        .and_then(|value| value["stringValue"].as_str())
        .unwrap_or_default();
    assert!(name.ends_with("Thumbnail"), "{job:#?}");
    assert_eq!(
        json_attribute(job, "connection"),
        Some(&string_value("sync"))
    );
    assert_eq!(json_attribute(job, "attempt"), Some(&string_value("1")));
    for field in ["id", "queue"] {
        assert_ne!(json_attribute(job, field), None, "{field} in {job:#?}");
    }
    assert_not_mapped(job);

    // The job continues the trace of the request that dispatched the job.
    let request = span_named(spans, "GET /api/dispatch");
    assert_eq!(job["traceId"], request["traceId"]);
    assert_eq!(job["parentSpanId"], request["spanId"]);
}

/// Returns the name of the instrumentation scope that `body`, the body of a trace
/// request, sends the span named `name` under.
fn scope_of<'a>(body: &'a Value, name: &str) -> Option<&'a str> {
    body["resourceSpans"][0]["scopeSpans"]
        .as_array()?
        .iter()
        .find(|entry| {
            entry["spans"]
                .as_array()
                .is_some_and(|spans| spans.iter().any(|span| span["name"] == name))
        })?["scope"]["name"]
        .as_str()
}

/// Checks that the spans of Laravel go out under the scope `laravel`, and the
/// phase spans under the scope of the Flare client. Flare recognizes the spans of
/// Laravel by that scope.
fn assert_scopes(bodies: &[Value]) {
    let scope = |name: &str| bodies.iter().find_map(|body| scope_of(body, name));

    assert_eq!(scope("import"), Some("laravel"), "{bodies:#?}");
    assert_eq!(scope("GET /api/orders"), Some("laravel"));
    assert_eq!(scope("Routing"), Some("flareapp"));

    // A trace stays in one request, also with two scopes.
    let orders = bodies
        .iter()
        .find(|body| scope_of(body, "GET /api/orders").is_some());
    assert_eq!(
        orders.and_then(|body| scope_of(body, "Routing")),
        Some("flareapp")
    );
}

/// Returns the phase spans of `request`, in the order of their start.
fn phases<'a>(spans: &'a [Value], request: &Value) -> Vec<&'a Value> {
    let mut phases: Vec<&Value> = spans
        .iter()
        .filter(|span| span["parentSpanId"] == request["spanId"])
        .filter(|span| {
            json_attribute(span, "flare.span_type")
                .and_then(|value| value["stringValue"].as_str())
                .is_some_and(|span_type| span_type.starts_with("php_"))
        })
        .collect();
    phases.sort_by_key(|span| span["startTimeUnixNano"].as_u64());

    phases
}

/// Checks the phase spans of a route in the `api` group, and of a route outside
/// the groups.
fn assert_phases(spans: &[Value]) {
    let orders = span_named(spans, "GET /api/orders");
    let order_phases = phases(spans, orders);
    let names: Vec<&Value> = order_phases.iter().map(|phase| &phase["name"]).collect();
    assert_eq!(
        names,
        [
            "Global Middleware (before)",
            "Routing",
            "Middleware (before)",
            "Response"
        ],
        "{order_phases:#?}"
    );
    assert_eq!(
        json_attribute(order_phases[1], "flare.span_type"),
        Some(&string_value("php_routing"))
    );
    // The phases before the handler follow each other without a gap, and the
    // response ends with the request.
    assert_eq!(
        order_phases[0]["startTimeUnixNano"],
        orders["startTimeUnixNano"]
    );
    assert_eq!(
        order_phases[1]["startTimeUnixNano"],
        order_phases[0]["endTimeUnixNano"]
    );
    assert_eq!(
        order_phases[2]["startTimeUnixNano"],
        order_phases[1]["endTimeUnixNano"]
    );
    assert_eq!(
        order_phases[3]["endTimeUnixNano"],
        orders["endTimeUnixNano"]
    );
    assert_eq!(json_attribute(orders, "flare.laravel.routing_end"), None);

    let answer = span_named(spans, "GET /answer");
    let names: Vec<Value> = phases(spans, answer)
        .iter()
        .map(|phase| phase["name"].clone())
        .collect();
    assert_eq!(names, ["Global Middleware (before)", "Response"]);
}
