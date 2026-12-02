//! The `flare:test` command: checks the Flare setup and sends a test report.
//!
//! A developer runs the command after the install. The command shows whether a
//! Flare key is set, and the endpoint and the environment of the [`Flare`] config
//! section. Then the command sends one test report to Flare. The PHP client of
//! Flare has the same command, `php artisan flare:test`.
//!
//! The command reads the endpoint and the environment only from the [`Flare`]
//! section, not from the running Flare client. The app can set them in code, on
//! the config that the app passes to the provider, or with `#[flareapp::main]`.
//! The command then still shows the default endpoint, or the environment of
//! Laravel.

use std::panic::Location;
use std::time::Duration;

use laravel::config::Section;
use laravel::config::app::{App, Environment};
use laravel::console::{Console, clap};

use flareapp_core::{DEFAULT_ENDPOINT, Report};

use crate::config::{Flare, non_blank};

/// How long the command waits until the Flare client sent the test report.
const SEND_TIMEOUT: Duration = Duration::from_secs(15);

/// The exception class of the test report.
const TEST_CLASS: &str = "flareapp_laravel::FlareTest";

/// The message of the test report.
const TEST_MESSAGE: &str = "This is a test report from the Flare client for Laravel for Rust";

/// Checks the Flare setup and sends a test report to Flare.
#[derive(clap::Parser)]
#[command(name = "flare:test")]
pub(crate) struct FlareTest;

#[laravel::console::command]
impl FlareTest {
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "Laravel commands are async"
    )]
    async fn handle(
        self,
        console: &mut Console,
        flare: Section<Flare>,
        app: Section<App>,
    ) -> laravel::Result<u8> {
        let is_testing = matches!(app.env, Environment::Testing);
        let client = flareapp_core::active_client().filter(|_| !is_testing);
        let has_key = client.is_some() || non_blank(flare.key.as_deref()).is_some();

        console.line(format!(
            "Flare key: {}",
            if has_key { "set" } else { "not set" }
        ));
        console.line(format!("Endpoint: {}", endpoint(&flare)));
        console.line(format!("Environment: {}", environment(&flare, &app)));

        let Some(client) = client else {
            console.error(disabled_message(is_testing));

            return Ok(1);
        };

        let report = Report::new(TEST_CLASS, TEST_MESSAGE, Location::caller());
        let Some(id) = client.send_report(report) else {
            console.error(
                "The Flare client did not queue the test report. A `before_send` hook can drop it.",
            );

            return Ok(1);
        };

        if !client.flush(SEND_TIMEOUT) {
            console.error(format!(
                "The Flare client could not send the test report in {} seconds. \
                 Make sure that this machine can reach {}. Run the command again with FLARE_DEBUG=true to see the error.",
                SEND_TIMEOUT.as_secs(),
                endpoint(&flare),
            ));

            return Ok(1);
        }

        console.success(format!("The Flare client sent the test report {id}."));
        console.line(
            "The Flare client cannot see the answer of Flare. Open your project in Flare and look \
             for the report. If the report is missing, run the command again with FLARE_DEBUG=true \
             to see the error, like a wrong key.",
        );

        Ok(0)
    }
}

/// Returns the endpoint of the `Flare` section, or the default endpoint with the
/// mark `(default)` when the section has no endpoint.
///
/// The function does not read the running Flare client. An endpoint that the app
/// set in code is not in the returned text.
fn endpoint(flare: &Flare) -> String {
    non_blank(flare.endpoint.as_deref())
        .map_or_else(|| format!("{DEFAULT_ENDPOINT} (default)"), str::to_owned)
}

/// Returns the environment of the `Flare` section, or the environment of Laravel
/// when the section has no environment.
///
/// The function does not read the running Flare client. An environment that the
/// app set in code is not in the returned text.
fn environment(flare: &Flare, app: &App) -> String {
    non_blank(flare.environment.as_deref())
        .map_or_else(|| app.env.as_str().to_owned(), str::to_owned)
}

/// Returns the text that says why Flare is off, and how to turn Flare on.
fn disabled_message(is_testing: bool) -> &'static str {
    if is_testing {
        "Flare is off in the `testing` environment. Set APP_ENV to another value, like `local`, and run the command again."
    } else {
        "Flare is off, because no Flare key is set. Add FLARE_KEY=<your key> to your .env file and run the command again. You find the key in the settings of your project in Flare."
    }
}
