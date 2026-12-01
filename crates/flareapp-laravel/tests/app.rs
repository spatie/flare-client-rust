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
use laravel::console::{Console, clap};
use laravel::routing::Router;
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};
use serde_json::{Value, json};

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
        tracing::error!("the import skipped a row");
        laravel::report(std::io::Error::other("a row has no price"));
        console.info("Imported");

        Ok(())
    }
}

/// The user of the app. The `/account` route runs as this user.
#[derive(Debug, Clone)]
struct Customer {
    id: u64,
    email: String,
}

impl laravel::auth::Authenticatable for Customer {
    type Id = u64;

    fn auth_id(&self) -> u64 {
        self.id
    }

    fn auth_password(&self) -> Option<&laravel::hash::PasswordHash> {
        None
    }

    fn remember_token(&self) -> Option<&str> {
        None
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
        laravel::context::add("thumbnail", "ready");
        tracing::error!("the thumbnail lost its colors");
        laravel::report(std::io::Error::other("the image is too large"));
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

/// Builds the app of the test, with the provider of Flare and a route for each
/// case that the test checks.
fn app(config: Config) -> Application {
    Application::configure()
        .replace_env(Env::from_iter([
            ("APP_ENV", "staging"),
            // The `Flare` section reads this variable, and wins over `APP_ENV`.
            ("FLARE_ENVIRONMENT", "qa"),
            // Outside `local`, Laravel logs the summary line of a request at `debug`.
            // With this level, the line becomes an event on the span of the request.
            ("LOG_LEVEL", "warn,laravel::request=debug"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            // The job of `/dispatch` runs right away, in the request.
            ("QUEUE_CONNECTION", "sync"),
            ("MAIL_MAILER", "log"),
            // The `web` routes need a key for their cookies, and a session store.
            (
                "APP_KEY",
                "base64:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=",
            ),
            ("SESSION_DRIVER", "memory"),
        ]))
        .with_providers(|providers| {
            providers.add(
                FlareServiceProvider::new(config).user(|customer: &Customer| {
                    flareapp_core::User::new(customer.id.to_string()).email(&customer.email)
                }),
            );
        })
        .with_config(|config, _| {
            config.section_mut::<Flare>().send_logs = Some(tracing::Level::WARN);
        })
        .with_errors(|errors, _| {
            errors.dont_report::<std::fmt::Error>();
        })
        .with_routing(|routing, _| {
            routing.web(|route: &mut Router| {
                route.get("/account", async || {
                    Err::<String, _>(laravel::Error::msg("the account page broke"))
                });
            });
            routing.routes(|route: &mut Router| {
                route.get("/fail", async || {
                    laravel::context::add("tenant", "acme");
                    laravel::context::add_hidden("token", "private-context-token");
                    tokio::task::yield_now().await;
                    tracing::warn!(
                        target: "sqlx::query",
                        summary = "SELECT * FROM users",
                        db.statement = "\nSELECT * FROM users WHERE email = 'ann@example.com'\n",
                        elapsed_secs = 2.5,
                        "slow statement"
                    );

                    Err::<String, _>(laravel::Error::msg("the refund gateway timed out"))
                });
                route.get("/report", async || {
                    tracing::error!("the disk is almost full");
                    laravel::report(std::io::Error::other("disk full"));
                    "reported"
                });
                route.get("/forbidden", async || Err::<String, _>(laravel::abort(403)));
                route.get("/ignored", async || {
                    Err::<String, _>(laravel::Error::from(std::fmt::Error))
                });
                route.get("/discard", async || {
                    Err::<String, _>(laravel::Error::msg("discard this report"))
                });
                route.get("/panic", broken_card_reader);
                route.get("/mail", async || {
                    laravel::mail::to("jane@example.com")
                        .send(
                            laravel::mail::Message::new()
                                .subject("Reset your password")
                                .text("Open https://example.com/reset/s3cret-token"),
                        )
                        .await?;
                    tracing::info!(to = "an app line", "the app line stays");

                    Err::<String, _>(laravel::Error::msg("the mail page broke"))
                });
                route.get("/reset-password/{token}", async || {
                    Err::<String, _>(laravel::Error::msg("the reset page broke"))
                });
                route.get("/answer", async || {
                    let rows = laravel::db::query!("SELECT 42 AS answer").select().await?;

                    Ok::<_, laravel::Error>(format!("{} rows", rows.len()))
                });
                route.get("/lookup", lookup);
            });
            routing.api(|route: &mut Router| {
                route.get("/orders", async || "no orders");
                route.get("/dispatch", async || {
                    laravel::context::add("tenant", "studio");
                    Thumbnail.dispatch().await?;
                    laravel::report(std::io::Error::other("after the thumbnail"));

                    Ok::<_, laravel::Error>("dispatched")
                });
            });
        })
        .with_commands(|commands, _| {
            commands.add::<Import>();
        })
        .create()
}

/// Sends the requests and runs the command that the test checks.
async fn send_requests(app: &Application) {
    app.get("/fail")
        .header("host", "localhost:8000")
        .await
        .assert_status(500);
    app.get("/report").await.assert_ok();
    app.get("/forbidden").await.assert_status(403);
    app.get("/missing").await.assert_status(404);
    app.get("/ignored")
        .await
        .assert_status(500)
        .assert_nothing_reported();
    app.get("/discard").await.assert_status(500);
    app.get("/panic").await.assert_status(500);
    app.get("/mail").await.assert_status(500);
    let customer = Customer {
        id: 42,
        email: "customer42@example.com".to_owned(),
    };
    app.get("/account")
        .acting_as(&customer)
        .await
        .assert_status(500);
    app.get(format!(
        "/reset-password/{RESET_TOKEN}?email=taylor%40laravel.com"
    ))
    .await
    .assert_status(500);
    app.get("/answer").await.assert_ok();
    app.get("/lookup").await.assert_status(500);
    app.get("/api/orders").await.assert_ok();
    app.get("/api/dispatch").await.assert_ok();
    app.command("import").await.assert_successful();
}

#[tokio::test]
async fn sends_the_errors_and_the_traces_of_a_laravel_app() {
    let transport = FakeTransport::default();
    let config = Config::new()
        .api_key("secret")
        .otlp_protocol(OtlpProtocol::HttpJson)
        .traces_sample_rate(1.0)
        .before_send(|report| {
            report.set_attribute("app.reviewed", true);

            report.message() != "discard this report"
        })
        .transport(transport.clone());

    let app = app(config);
    let logs = app.init_logging().expect("the logger installs");

    send_requests(&app).await;

    // Stopping the logger shuts the tracer provider down, which flushes Flare.
    drop(logs);
    flareapp_core::flush(Duration::from_secs(2));

    let reports = transport.bodies("/v1/errors");
    // `send_logs` of the section sends the lines at warn and above.
    let logs = transport.log_records();
    assert_reports(&reports);
    assert_no_sql_literal(&reports, &logs);
    assert_entry_points(&reports, &logs);
    assert_work_details(&reports);
    assert_no_mail_content(&reports, &logs);
    assert_spans(&transport.spans());
    assert_scopes(&transport.bodies("/v1/traces"));
    assert_no_phases(&transport.spans());
    assert_reset_link_is_redacted(&reports, &logs, &transport.spans());
    assert_query_events(&reports);

    drop(app);
    assert!(flareapp_core::active_client().is_none());
}

/// The value that the `/lookup` route binds to its query.
const BOUND_EMAIL: &str = "zoe@example.com";

/// Runs a query with a bound value and a literal, and then fails.
async fn lookup() -> laravel::Result<String> {
    let email = BOUND_EMAIL;
    laravel::db::query!("SELECT {email} AS email, 'platinum' AS tier")
        .select()
        .await?;

    Err(laravel::Error::msg("the lookup broke"))
}

/// Checks that the report of `/lookup` has the query of that request, without
/// the bound value and the literal, and none of the query of `/answer`. Without
/// the `database` feature, the provider records no queries.
fn assert_query_events(reports: &[Value]) {
    if !cfg!(feature = "database") {
        return;
    }
    let failed = report(reports, "the lookup broke");
    let queries: Vec<&Value> = failed["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|event| event["type"] == "php_query")
        .collect();
    let statements: Vec<&Value> = queries
        .iter()
        .map(|query| &query["attributes"]["db.statement"])
        .collect();
    assert_eq!(statements, ["SELECT ? AS email, ? AS tier"], "{failed:#?}");

    let query = queries[0];
    assert_eq!(query["attributes"]["laravel.db.connection"], "sqlite");
    assert!(
        query["attributes"]["code.file.path"]
            .as_str()
            .is_some_and(|file| file.ends_with("tests/app.rs")),
        "{query:#?}"
    );
    let start = query["startTimeUnixNano"].as_u64().unwrap_or_default();
    let end = query["endTimeUnixNano"].as_u64().unwrap_or_default();
    assert!(start > 0 && start <= end, "{query:#?}");

    let text = failed.to_string();
    for value in [BOUND_EMAIL, "platinum"] {
        assert!(!text.contains(value), "{value} in {failed:#?}");
    }
}

/// The token of the password reset request in the test.
const RESET_TOKEN: &str = "4Fq9ZxLmK2pT";

/// Checks that the report, the log line, the spans and the entry point of the password reset
/// request hold neither the token nor the email address. The check covers each span of the trace
/// of the request, with the names of the events.
fn assert_reset_link_is_redacted(reports: &[Value], logs: &[Value], spans: &[Value]) {
    let failed = report(reports, "the reset page broke");
    let url = "http://localhost/reset-password/REDACTED?email=REDACTED";
    assert_eq!(failed["attributes"]["url.full"], url, "{failed:#?}");
    assert_eq!(
        failed["attributes"]["url.path"], "/reset-password/REDACTED",
        "{failed:#?}"
    );
    assert_eq!(
        entry_point_attribute(failed, "flare.entry_point.value"),
        Some(url),
        "{failed:#?}"
    );

    let request = span_named(spans, "GET /reset-password/{token}");
    assert_eq!(
        json_attribute(request, "url.full"),
        Some(&string_value(url))
    );
    assert_eq!(
        json_attribute(request, "url.path"),
        Some(&string_value("/reset-password/REDACTED"))
    );
    let has_summary_line = request["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|event| event["name"].as_str())
        .any(|name| name.starts_with("GET /reset-password/REDACTED 500 "));
    assert!(has_summary_line, "{request:#?}");

    let line = log(logs, "the reset page broke");
    let trace = spans
        .iter()
        .filter(|span| span["traceId"] == request["traceId"]);

    for item in [failed, line].into_iter().chain(trace) {
        let text = item.to_string();
        for secret in [RESET_TOKEN, "taylor", "laravel.com"] {
            assert!(!text.contains(secret), "{secret} in {item:#?}");
        }
    }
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
/// and the panic. The command and the job call `laravel::report()` too.
fn assert_reports(reports: &[Value]) {
    assert_eq!(reports.len(), 10, "{reports:#?}");

    for report in reports {
        assert_eq!(report["attributes"]["app.reviewed"], true, "{report:#?}");
        assert!(
            !report.to_string().contains("private-context-token"),
            "{report:#?}"
        );
    }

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
    assert_eq!(
        failed["attributes"]["context.laravel"],
        json!({ "tenant": "acme" })
    );

    let reported = report(reports, "disk full");
    assert_eq!(reported["handled"], true, "{reported:#?}");
    assert!(reported["attributes"].get("context.laravel").is_none());
    assert!(
        reported["exceptionClass"]
            .as_str()
            .is_some_and(|class| class.ends_with("io::error::Error")),
        "{reported:#?}"
    );

    let job = report(reports, "the image is too large");
    assert_eq!(
        job["attributes"]["context.laravel"],
        json!({ "tenant": "studio", "thumbnail": "ready" })
    );
    let after_job = report(reports, "after the thumbnail");
    assert_eq!(
        after_job["attributes"]["context.laravel"],
        json!({ "tenant": "studio" })
    );
    let command = report(reports, "a row has no price");
    assert!(command["attributes"].get("context.laravel").is_none());
    assert!(command["attributes"].get("url.full").is_none());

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

/// Returns the attribute `key` of a report or a log record. A report has its
/// attributes as a JSON object, and a log record has them as OTLP attributes.
fn entry_point_attribute<'a>(item: &'a Value, key: &str) -> Option<&'a str> {
    match &item["attributes"] {
        Value::Object(attributes) => attributes.get(key)?.as_str(),
        _ => json_attribute(item, key)?["stringValue"].as_str(),
    }
}

/// Checks that `item`, a report or a log record, has the entry point type
/// `kind`, and a handler identifier for which `identifier` returns `true`.
fn assert_entry_point<F: FnOnce(&str) -> bool>(item: &Value, kind: &str, identifier: F) {
    assert_eq!(
        entry_point_attribute(item, "flare.entry_point.type"),
        Some(kind),
        "{item:#?}"
    );
    assert!(
        entry_point_attribute(item, "flare.entry_point.handler.identifier").is_some_and(identifier),
        "{item:#?}"
    );
}

/// Returns the log record whose message is `message`.
#[expect(clippy::panic, reason = "a missing log record fails the test")]
fn log<'a>(logs: &'a [Value], message: &str) -> &'a Value {
    logs.iter()
        .find(|log| log["body"]["stringValue"] == message)
        .unwrap_or_else(|| panic!("no log record with the message {message} in {logs:#?}"))
}

/// Checks the entry points of the reports and the log records of a request, a
/// job and a command. The entry points come from the `tracing` spans of Laravel,
/// not from the attributes of the spans that go to Flare.
fn assert_entry_points(reports: &[Value], logs: &[Value]) {
    let is_report_route = |identifier: &str| identifier == "GET /report";
    for item in [
        report(reports, "disk full"),
        log(logs, "the disk is almost full"),
    ] {
        assert_entry_point(item, "web", is_report_route);
        // The middleware adds the full URL and the framework to the entry point.
        assert!(
            entry_point_attribute(item, "flare.entry_point.value")
                .is_some_and(|url| url.starts_with("http") && url.ends_with("/report")),
            "{item:#?}"
        );
        assert_eq!(
            entry_point_attribute(item, "flare.entry_point.handler.type"),
            Some("laravel_route"),
            "{item:#?}"
        );
    }

    let is_job = |identifier: &str| identifier.ends_with("Thumbnail");
    for item in [
        report(reports, "the image is too large"),
        log(logs, "the thumbnail lost its colors"),
    ] {
        assert_entry_point(item, "queue", is_job);
        assert_eq!(
            entry_point_attribute(item, "flare.entry_point.handler.type"),
            Some("laravel_job"),
            "{item:#?}"
        );
    }

    // A command is listed under its name. The value of the entry point is the
    // command line of the process.
    let is_import = |identifier: &str| identifier == "import";
    for item in [
        report(reports, "a row has no price"),
        log(logs, "the import skipped a row"),
    ] {
        assert_entry_point(item, "cli", is_import);
        assert_eq!(
            entry_point_attribute(item, "flare.entry_point.handler.type"),
            Some("laravel_command"),
            "{item:#?}"
        );
    }
}

/// Checks the details of the work on reports: the request ID of a request, and
/// the `laravel.job.*` attributes of a job.
fn assert_work_details(reports: &[Value]) {
    let failed = &report(reports, "the refund gateway timed out")["attributes"];
    assert!(
        failed["laravel.request.id"]
            .as_str()
            .is_some_and(|id| !id.is_empty()),
        "{failed:#?}"
    );
    assert!(failed.get("laravel.job.name").is_none(), "{failed:#?}");

    let account = &report(reports, "the account page broke")["attributes"];
    assert_eq!(account["user.id"], "42", "{account:#?}");
    assert_eq!(
        account["user.email"], "customer42@example.com",
        "{account:#?}"
    );
    // The user belongs to the scope of the request of `/account` only.
    assert!(failed.get("user.id").is_none(), "{failed:#?}");

    let job = &report(reports, "the image is too large")["attributes"];
    assert!(
        job["laravel.job.name"]
            .as_str()
            .is_some_and(|name| name.ends_with("Thumbnail")),
        "{job:#?}"
    );
    assert!(job["laravel.job.uuid"].as_str().is_some(), "{job:#?}");
    assert!(job["laravel.job.queue.name"].as_str().is_some(), "{job:#?}");
    assert_eq!(job["laravel.job.attempts"], 1, "{job:#?}");
}

/// Checks that the `log` mailer sent no part of its email to Flare, in the
/// breadcrumbs of the report or in the log records.
fn assert_no_mail_content(reports: &[Value], logs: &[Value]) {
    let failed = report(reports, "the mail page broke");
    let breadcrumbs = failed["events"].to_string();
    assert!(breadcrumbs.contains("the app line stays"), "{failed:#?}");

    // Each request has a scope of its own, so a later report has none of the
    // breadcrumbs of this request.
    let later = report(reports, "the reset page broke")["events"].to_string();
    assert!(!later.contains("the app line stays"), "{later}");
    assert!(!later.contains("the refund gateway timed out"), "{later}");

    let everything = format!("{reports:?}{logs:?}");
    for text in [
        "Reset your password",
        "s3cret-token",
        "jane@example.com",
        "Mail logged",
    ] {
        assert!(!everything.contains(text), "{text} reached Flare");
    }
}

/// The attributes that the Flare client does not add to the spans of Laravel,
/// because the Flare backend maps the spans of Laravel itself.
const FLARE_ATTRIBUTES: [&str; 7] = [
    "flare.span_type",
    "flare.entry_point.type",
    "flare.entry_point.value",
    "flare.entry_point.handler.identifier",
    "flare.entry_point.handler.type",
    "process.command",
    "flare.framework.name",
];

/// Checks that `span` has none of the Flare attributes.
fn assert_no_flare_attributes(span: &Value) {
    for key in FLARE_ATTRIBUTES {
        assert_eq!(json_attribute(span, key), None, "{key} in {span:#?}");
    }
}

/// Checks the span of a request, of a query, of a command and of a job.
fn assert_spans(spans: &[Value]) {
    let request = span_named(spans, "GET /fail");
    assert_no_flare_attributes(request);
    assert_eq!(
        json_attribute(request, "url.full"),
        Some(&string_value("http://localhost:8000/fail"))
    );
    assert_eq!(
        json_attribute(request, "server.address"),
        Some(&string_value("localhost"))
    );
    assert_eq!(
        json_attribute(request, "server.port"),
        Some(&json!({ "intValue": 8000 }))
    );

    // Laravel replaces the literals of the SQL with `?`, and names the span after
    // the operation, because the query reads no table.
    let query = span_named(spans, "SELECT");
    let answer = span_named(spans, "GET /answer");
    assert_eq!(query["parentSpanId"], answer["spanId"]);
    assert_no_flare_attributes(query);
    assert_eq!(
        json_attribute(query, "db.system.name"),
        Some(&string_value("sqlite"))
    );
    assert_eq!(
        json_attribute(query, "db.query.text"),
        Some(&string_value("SELECT ? AS answer"))
    );

    assert_command(spans);
    assert_job(spans);
}

/// The attributes that only the Flare backend gives to a job span of Laravel.
const MAPPED_BY_FLARE: [&str; 7] = [
    "laravel.job.name",
    "laravel.job.class",
    "laravel.job.uuid",
    "laravel.job.queue.name",
    "laravel.job.queue.connection_name",
    "laravel.job.attempts",
    "laravel.job.success",
];

/// Checks that `span` goes out as Laravel recorded the span: without the Flare
/// attributes, and without the attributes that the Flare backend adds.
fn assert_not_mapped(span: &Value) {
    assert_no_flare_attributes(span);
    for key in MAPPED_BY_FLARE {
        assert_eq!(json_attribute(span, key), None, "{key} in {span:#?}");
    }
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
    // The command runs in this test process, so the command span gets the
    // arguments of the test binary.
    let args: Vec<Value> = std::env::args()
        .skip(1)
        .map(|arg| string_value(&arg))
        .collect();
    assert_eq!(
        json_attribute(command, "process.command_args"),
        Some(&json!({ "arrayValue": { "values": args } })),
        "{command:#?}"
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

/// Checks that the spans of Laravel go out under the scope `laravel`. Flare
/// recognizes the spans of Laravel by that scope.
fn assert_scopes(bodies: &[Value]) {
    let scope = |name: &str| bodies.iter().find_map(|body| scope_of(body, name));

    assert_eq!(scope("import"), Some("laravel"), "{bodies:#?}");
    assert_eq!(scope("GET /api/orders"), Some("laravel"));
}

/// Returns the phase spans of `request`, in the order of their start.
fn phases<'a>(spans: &'a [Value], request: &Value) -> Vec<&'a Value> {
    let mut phases: Vec<&Value> = spans
        .iter()
        .filter(|span| span["parentSpanId"] == request["spanId"])
        .filter(|span| {
            json_attribute(span, "flare.span_type")
                .and_then(|value| value["stringValue"].as_str())
                .is_some_and(|span_type| span_type.starts_with("laravel_otel_"))
        })
        .collect();
    phases.sort_by_key(|span| span["startTimeUnixNano"].as_u64());

    phases
}

/// Checks that no phase spans go out, and that no times of the phases stay on a
/// span, because the phase spans are off. See `PHASE_SPANS` in `src/phases.rs`.
fn assert_no_phases(spans: &[Value]) {
    for name in ["GET /api/orders", "GET /answer"] {
        let request = span_named(spans, name);
        assert_eq!(phases(spans, request), Vec::<&Value>::new(), "{name}");
    }
    for span in spans {
        let has_times = span["attributes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|attribute| attribute["key"].as_str())
            .any(|key| key.starts_with("flare.laravel."));
        assert!(!has_times, "{span:#?}");
    }
}

/// Checks the phase spans of a route in the `api` group, and of a route outside
/// the groups. The phase spans go out under the scope of the Flare client, in the
/// same request to Flare as their request span.
#[expect(
    dead_code,
    reason = "the phase spans are off; call this function instead of `assert_no_phases` when `PHASE_SPANS` is on"
)]
fn assert_phases(spans: &[Value], bodies: &[Value]) {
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
        Some(&string_value("laravel_otel_routing"))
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

    // A trace stays in one request, also with two scopes.
    let orders = bodies
        .iter()
        .find(|body| scope_of(body, "GET /api/orders").is_some());
    assert_eq!(
        orders.and_then(|body| scope_of(body, "Routing")),
        Some("flareapp")
    );
}

/// Checks that the slow statement line of sqlx, with its literal, reached
/// neither the breadcrumbs of the reports nor the logs.
fn assert_no_sql_literal(reports: &[Value], logs: &[Value]) {
    let literal = "ann@example.com";
    assert!(!Value::from(reports).to_string().contains(literal));
    assert!(!Value::from(logs).to_string().contains(literal));
    assert!(!Value::from(logs).to_string().contains("slow statement"));
}
