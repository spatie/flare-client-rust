//! Connects Flare to Laravel for Rust: the errors, logs and traces of a Laravel app
//! go to Flare.
//!
//! Apps use this crate through the feature `laravel` of `flareapp`. Add the
//! provider to the application with `flareapp::laravel::provider`, which gives
//! the config the default transport of `flareapp`:
//!
//! ```text
//! providers.add(flareapp::laravel::provider(flareapp::config!()));
//! ```
//!
//! With this crate alone, give the config a transport yourself:
//!
//! ```no_run
//! use flareapp_core::Config;
//! use flareapp_laravel::FlareServiceProvider;
//! # #[derive(Debug)]
//! # struct MyTransport;
//! # impl flareapp_core::Transport for MyTransport {
//! #     fn send(&self, _: &flareapp_core::Request) -> Result<flareapp_core::Response, flareapp_core::TransportError> {
//! #         unimplemented!()
//! #     }
//! # }
//!
//! fn main() -> std::process::ExitCode {
//!     let config = Config::new().transport(MyTransport);
//!
//!     laravel::Application::configure()
//!         .with_providers(|providers| {
//!             providers.add(FlareServiceProvider::new(config));
//!         })
//!         .run()
//! }
//! ```
//!
//! # What the provider does
//!
//! - The provider starts the Flare client with the config, unless the Flare client
//!   already runs, for example from `#[flareapp::main]`. When the config has no
//!   environment, the environment of Laravel (`APP_ENV`) becomes the Flare
//!   environment.
//! - The provider reports every failure of the app: failed requests, jobs,
//!   scheduled tasks and workflows, and calls of `laravel::report()`. A failure
//!   is an error with a `5xx` status, as Laravel decides. A report from
//!   `laravel::report()` is handled, and the other reports are not.
//! - The provider sends the spans of Laravel to Flare as traces, through the
//!   OpenTelemetry bridge of Flare. Laravel continues incoming `traceparent`
//!   headers, and adds them to outgoing HTTP calls and queued jobs.
//! - The provider adds the Flare `tracing` layer to the logger of Laravel. The
//!   layer keeps breadcrumbs for reports. Logs go to Flare only after
//!   [`FlareServiceProvider::send_logs`], because logs use your Flare log quota.
//! - A middleware adds the URL, the redacted headers, the client IP address and
//!   the user agent to reports and to the span of the request.
//!
//! In the `testing` environment of Laravel, the provider does nothing.
//!
//! # Panics
//!
//! Laravel catches the panics of requests, jobs and scheduled tasks, and the
//! provider reports them as failures. The provider does not install the panic
//! hook of Flare. Laravel installs its own panic hook before any provider runs,
//! and a Flare hook on top of that hook reports each caught panic a second time.
//!
//! To also report the panics that Laravel does not catch, like a panic in a thread
//! that the app starts, start Flare in `main` with `#[flareapp::main]`. The Flare
//! panic hook then sits below the panic hook of Laravel.
//!
//! # Limits
//!
//! - A report has the whole stack trace of the error only when `RUST_BACKTRACE` or
//!   `RUST_LIB_BACKTRACE` is on, because Laravel captures the stack trace only
//!   then. Without that stack trace, a report has one frame: the place where the
//!   error started, like the `?` that converted the error. The report of a panic
//!   always has one frame, the place of the panic.
//! - The provider finds a call of `laravel::report()` by its name on the call
//!   stack. A binary without symbols has no names, for example a build with
//!   `strip = true`. Each report of such a binary is not handled, also a report
//!   from `laravel::report()`.
//! - The provider replaces the OTLP exporter of Laravel, which the `OTEL_*`
//!   variables configure. Flare gets the spans instead.
//! - Reports do not have the user yet.

mod report;
mod request;
mod spans;

use std::fmt;
use std::sync::{Mutex, PoisonError};

use laravel::config::app::Environment;
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;
use tracing::Level;

use flareapp_core::{Config, Guard};

/// The name of the framework in the resource, `flare.framework.name`.
const FRAMEWORK: &str = "laravel";

/// The Laravel service provider that connects Flare to the app.
///
/// Apps create the provider with `flareapp::laravel::provider`, which adds the
/// default transport of `flareapp` to the config. See [the crate docs](crate) for
/// what the provider does.
pub struct FlareServiceProvider {
    /// The config to start the Flare client with. The provider takes the config
    /// out when the provider starts the Flare client.
    config: Mutex<Option<Config>>,
    /// The guard of the Flare client that the provider started. The guard sends
    /// the waiting data when the application stops.
    guard: Mutex<Option<Guard>>,
    /// The least serious level of the events that go to Flare as logs, or `None`
    /// to send no logs.
    send_logs: Option<Level>,
}

impl FlareServiceProvider {
    /// Creates the provider. The config needs a transport, because this crate has
    /// no HTTP client of its own.
    pub fn new(config: Config) -> Self {
        Self {
            config: Mutex::new(Some(config)),
            guard: Mutex::new(None),
            send_logs: None,
        }
    }

    /// Sends the events at `level` or more serious to Flare as logs, like
    /// `FlareLayer::send_logs` of `flareapp-tracing`. Off by default, because logs
    /// use your Flare log quota.
    #[must_use]
    pub fn send_logs(mut self, level: Level) -> Self {
        self.send_logs = Some(level);

        self
    }

    /// Starts the Flare client, unless a Flare client already runs. Returns `true`
    /// when a Flare client runs after the call.
    fn start(&self, environment: &str) -> bool {
        if flareapp_core::active_client().is_none() {
            let config = self
                .config
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(config) = config {
                let guard = flareapp_core::init(config.default_environment(environment));
                *self.guard.lock().unwrap_or_else(PoisonError::into_inner) = Some(guard);
            }
        }

        let Some(client) = flareapp_core::active_client() else {
            return false;
        };
        client.set_framework(FRAMEWORK, Some(laravel::VERSION.to_owned()));

        true
    }
}

impl fmt::Debug for FlareServiceProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FlareServiceProvider")
            .finish_non_exhaustive()
    }
}

impl ServiceProvider for FlareServiceProvider {
    fn register(&self, app: &mut Registrar) {
        let environment = &app.config().app.env;
        if matches!(environment, Environment::Testing) {
            return;
        }
        let environment = environment.as_str().to_owned();
        if !self.start(&environment) {
            return;
        }

        let mut layer = flareapp_tracing::layer();
        if let Some(level) = self.send_logs {
            layer = layer.send_logs(level);
        }
        app.logging().layer(layer);
        app.logging().tracer_provider(spans::tracer_provider());
        app.errors().report_all(report::report);
        app.middleware().append(request::RequestDetailsMiddleware);
    }
}
