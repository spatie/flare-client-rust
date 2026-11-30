//! Runs a Laravel app with the Flare provider against a fake transport, and reads
//! what the Flare client sent.
//!
//! Installing the logger of Laravel sets the subscriber of the process. So this
//! file is its own test binary, with one test.

use std::time::Duration;

use laravel::Application;
use laravel::config::Env;
use laravel::console::Console;
use laravel::routing::Router;
use laravel::testing::{MakesConsoleRequests, MakesHttpRequests};
use serde_json::Value;

use flareapp_core::test_support::{FakeTransport, json_attribute, span_named, string_value};
use flareapp_core::{Config, OtlpProtocol};
use flareapp_laravel::FlareServiceProvider;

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
            ("LOG_LEVEL", "warn"),
        ]))
        .with_providers(|providers| {
            providers.add(FlareServiceProvider::new(config));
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
            });
        })
        .with_commands(|commands, _| {
            commands.add::<Import>();
        })
        .create();
    let logs = app.init_logging().expect("the logger installs");

    app.get("/fail").await.assert_status(500);
    app.get("/report").await.assert_ok();
    app.get("/panic").await.assert_status(500);
    app.command("import").await.assert_successful();

    // Stopping the logger shuts the tracer provider down, which flushes Flare.
    drop(logs);
    flareapp_core::flush(Duration::from_secs(2));

    let reports = transport.bodies("/v1/errors");
    assert_eq!(reports.len(), 3, "{reports:#?}");

    let failed = report(&reports, "the refund gateway timed out");
    assert_eq!(failed["exceptionClass"], "laravel::error::Message");
    assert_eq!(failed["handled"], false);
    assert!(
        failed["stacktrace"][0]["file"]
            .as_str()
            .is_some_and(|file| file.ends_with("tests/app.rs")),
        "{failed:#?}"
    );
    assert_eq!(
        failed["attributes"]["url.full"], "http://localhost/fail",
        "{failed:#?}"
    );
    assert!(failed["attributes"]["http.request.headers"].is_object());
    assert_eq!(
        failed["attributes"]["deployment.environment.name"],
        "staging"
    );

    let reported = report(&reports, "disk full");
    assert_eq!(reported["handled"], true, "{reported:#?}");
    assert!(
        reported["exceptionClass"]
            .as_str()
            .is_some_and(|class| class.ends_with("io::error::Error")),
        "{reported:#?}"
    );

    let panic = report(&reports, "the card reader broke");
    assert_eq!(panic["exceptionClass"], "Panic");
    assert_eq!(panic["handled"], false);
    assert!(
        panic["stacktrace"][0]["file"]
            .as_str()
            .is_some_and(|file| file.ends_with("tests/app.rs")),
        "{panic:#?}"
    );

    let spans = transport.spans();
    let request = span_named(&spans, "GET /fail");
    assert_eq!(
        json_attribute(request, "flare.span_type"),
        Some(&string_value("request"))
    );
    assert_eq!(
        json_attribute(request, "url.full"),
        Some(&string_value("http://localhost/fail"))
    );
    assert_eq!(
        json_attribute(request, "flare.entry_point.handler.type"),
        Some(&string_value("laravel_route"))
    );

    let command = span_named(&spans, "import");
    assert_eq!(
        json_attribute(command, "flare.span_type"),
        Some(&string_value("command"))
    );
    assert_eq!(
        json_attribute(command, "flare.entry_point.handler.type"),
        Some(&string_value("laravel_command"))
    );
}
