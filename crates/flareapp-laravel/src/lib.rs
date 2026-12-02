//! Connects Flare to Laravel for Rust: the errors, logs and traces of a Laravel app
//! go to Flare.
//!
//! Apps use this crate through the feature `laravel` of `flareapp`. A Laravel for
//! Rust app sets itself up in the `configure` function of `src/app.rs`. Add the
//! provider there with `flareapp::laravel::provider`, which gives the config the
//! default transport of `flareapp`:
//!
//! ```text
//! // src/app.rs
//! pub fn configure() -> ApplicationBuilder {
//!     Application::configure()
//!         .with_providers(|providers| {
//!             providers.add(flareapp::laravel::provider(flareapp::config!()));
//!         })
//!         // The routing, the middleware and the other settings of the app...
//! }
//! ```
//!
//! With this crate alone, give the config a transport yourself:
//!
//! ```no_run
//! use flareapp_core::Config;
//! use flareapp_laravel::FlareServiceProvider;
//! use laravel::Application;
//! use laravel::foundation::ApplicationBuilder;
//! # #[derive(Debug)]
//! # struct MyTransport;
//! # impl flareapp_core::Transport for MyTransport {
//! #     fn send(&self, _: &flareapp_core::Request) -> Result<flareapp_core::Response, flareapp_core::TransportError> {
//! #         unimplemented!()
//! #     }
//! # }
//!
//! pub fn configure() -> ApplicationBuilder {
//!     let config = Config::new().transport(MyTransport);
//!
//!     Application::configure().with_providers(|providers| {
//!         providers.add(FlareServiceProvider::new(config));
//!     })
//! }
//! ```
//!
//! # Configuration
//!
//! The provider reads the [`Flare`] config section, from the environment of
//! Laravel: `FLARE_KEY`, `FLARE_ENVIRONMENT`, `FLARE_TRACES_SAMPLE_RATE`,
//! `FLARE_ENDPOINT`, `FLARE_DEBUG`, `FLARE_SEND_LOGS` and
//! `FLARE_REPORT_QUERIES`. So `.env` and the variables of the process apply. An
//! app changes the settings in a `with_config` callback. See [`Flare`]. Tests of
//! the app run in the `testing` environment, where the provider does nothing.
//!
//! A setting that the section sets wins over the same setting of the config that
//! the app passes to the provider. A setting that the section leaves empty keeps
//! the value of that config. Settings that need code, like `before_send`, stay in
//! that config.
//!
//! # What the provider does
//!
//! - The provider starts the Flare client with the config and the [`Flare`]
//!   section, or reuses the Flare client if the client is already running, for
//!   example from `#[flareapp::main]`. A reused client keeps its settings, so the
//!   section then only changes `send_logs` and `report_queries`. When neither
//!   the section nor the config has an environment, the environment of Laravel
//!   (`APP_ENV`) becomes the Flare environment.
//! - The provider reports every failure of the app: failed requests, jobs,
//!   scheduled tasks and workflows, and calls of `laravel::report()`. A failure
//!   is an error with a `5xx` status, as Laravel decides. A report from
//!   `laravel::report()` is handled, and the other reports are not.
//! - The provider sends the spans of Laravel to Flare as traces, through the
//!   OpenTelemetry bridge of Flare. Laravel continues incoming `traceparent`
//!   headers, and adds them to outgoing HTTP calls and queued jobs. The spans go
//!   out under the instrumentation scope `laravel`, with the names, the kinds and
//!   the attributes that Laravel gives them. The Flare backend recognizes the
//!   spans of Laravel by that scope, and maps them to the requests, the commands
//!   and the jobs of Flare. The provider only adds data that Laravel does not
//!   record. The provider adds no Flare attributes to these spans, like
//!   `flare.span_type` or the entry point.
//! - The command span of the process gets the arguments of the process in
//!   `process.command_args`, without the program, like
//!   `["posts:publish", "--force"]`. The PHP client of Flare sends the same
//!   attribute. The scheduler starts the command of a task as a new process, like
//!   `app --no-interaction posts:publish`, so that command gets the arguments of
//!   the new process. A command that runs inside another span of the same
//!   process, like a command that a test runs, does not get the arguments.
//! - The trace of a request shows the phases of the request as child spans of
//!   the request span, like the PHP client of Flare: `Global Middleware (before)`,
//!   `Routing`, `Middleware (before)` and `Response`. Laravel has no events for
//!   these phases, so middleware of the provider record the time at the border
//!   of each phase. The handler has no span of its own. The middleware of a
//!   single route counts as handler time. A route outside the `web` and `api`
//!   groups only gets the spans `Global Middleware (before)` and `Response`. The
//!   phase spans are close, but not exact: the app adds the middleware of
//!   `with_middleware` after the provider, so that middleware can count in the
//!   phase next to its own phase.
//! - The provider adds the Flare `tracing` layer to the logger of Laravel. The
//!   layer keeps breadcrumbs for reports. Logs go to Flare only with
//!   `FLARE_SEND_LOGS`, like `FLARE_SEND_LOGS=info`, or the `send_logs` setting of
//!   [`Flare`], because logs use your Flare log quota.
//! - A middleware adds the URL, the server address and port, the redacted
//!   headers, the client IP address and the user agent to reports and to the span
//!   of the request.
//! - The provider adds the command `flare:test`, also when Flare is off. The
//!   command shows whether a Flare key is set, and the endpoint and the
//!   environment of the [`Flare`] section. Then the command sends a test report
//!   to Flare. The command does not show an endpoint or an environment that the
//!   app set in code, on the config of the provider or with `#[flareapp::main]`.
//!   The command then shows the default endpoint, or the environment of Laravel.
//!   Without a Flare key, or in the `testing` environment, the command says how
//!   to turn Flare on and exits with status 1.
//! - Each request, command, job, scheduled task, tick and workflow gets a Flare
//!   scope of its own. So a report only has the breadcrumbs and the glows of its
//!   own piece of work, and never the data of another request.
//! - Reports and logs get the entry point of their piece of work. A request is
//!   listed under its method and route, like `GET /users/{user}`, with the handler
//!   type `laravel_route`. A command, a scheduled task and a tick are listed under
//!   their name, like `posts:publish`, with the handler type `laravel_command`. A
//!   job is listed under its name, with the handler type `laravel_job`.
//! - The report of a request has the request ID of Laravel in
//!   `laravel.request.id`, the same ID as the `X-Request-Id` header of the
//!   response. The report of a job has the ID, the name, the queue, the
//!   connection and the attempt of the job, in the `laravel.job.*` attributes that
//!   Flare shows for Laravel jobs.
//! - With [`FlareServiceProvider::user`], the reports of web requests get the
//!   logged-in user.
//! - With the feature of the database driver, like `database-postgres`, a report
//!   shows the database queries of the request, command or job on the timeline,
//!   like the PHP client of Flare. A query shows the SQL, the connection, the
//!   time and the place in the code. A report keeps the last 100 queries.
//!   `FLARE_REPORT_QUERIES=false` turns the queries off. The features
//!   `laravel-sqlite`, `laravel-postgres` and `laravel-mysql` of `flareapp` turn
//!   on these features.
//!
//! # Privacy
//!
//! The provider keeps these kinds of private data out of Flare:
//!
//! - The layer ignores the log lines of Laravel that show the content of a
//!   message, like the preview of the `log` mailer and the `log` SMS sender.
//!   Laravel keeps these lines out of its own spans too.
//! - The layer ignores the statement lines of sqlx (target `sqlx::query`),
//!   because these lines quote the SQL with its values. The query spans of
//!   Laravel already carry the SQL without the values.
//! - The layer ignores the summary line that Laravel logs at the end of each
//!   request, like `GET /orders 200 3ms`. The line quotes the raw path, which can
//!   hold a reset token. The request span already has the method, the route and
//!   the status.
//! - A query on the timeline of a report never has the bound values. The
//!   provider replaces every literal in the SQL with `?`, like Laravel does for
//!   its query spans.
//! - On a route with a `token` parameter, like `/reset-password/{token}` or
//!   `/reset/t-{token}`, the provider redacts the path segment of the token. The
//!   provider also redacts the value of the `email` query parameter. This happens
//!   in the report, the request span and the entry point, as soon as Laravel
//!   knows the route. The provider also redacts the path in the names of the
//!   events on the request span.
//! - Like every Flare integration, the provider redacts sensitive headers and
//!   the signatures of signed URLs, like the `signature` of Laravel.
//!
//! The provider does not apply every rule of Laravel. Laravel sends only a fixed
//! list of fields of its own log lines to its spans. Laravel sends no log lines
//! of libraries. The Flare layer keeps every field of the other log lines of
//! Laravel, and keeps the log lines of other libraries. These lines become
//! breadcrumbs, and logs when `FLARE_SEND_LOGS` is on.
//!
//! # Context and filtering
//!
//! Values added with `laravel::context::add` appear in the `context.laravel`
//! attribute of error reports. Values added with `laravel::context::add_hidden`
//! stay out of reports. Laravel keeps the context with the request across
//! `.await`, and queued jobs inherit the context of the code that dispatched
//! them. Values added by a job stay in that job, and do not change the request
//! that dispatched it. Later requests and commands have their own context.
//!
//! The provider respects Laravel's error policy. Expected outcomes such as
//! `403`, `404` and validation errors do not become Flare reports. Use
//! `errors.dont_report::<YourError>()` in the application's `with_errors`
//! callback to exclude an error type, including one that would otherwise have
//! a `5xx` status.
//!
//! A `before_send` callback on the config passed to the provider can change or
//! discard reports. The callback receives the Laravel context and request data
//! too. Returning `false` discards the report.
//!
//! ```
//! use flareapp_core::Config;
//! use flareapp_laravel::FlareServiceProvider;
//!
//! let provider = FlareServiceProvider::new(Config::new().before_send(|report| {
//!     report.set_attribute("app.team", "billing");
//!
//!     true
//! }));
//! ```
//!
//! # Testing
//!
//! In the `testing` environment of Laravel, the provider does not start a Flare
//! client or register reporting hooks, even when a key is configured. Keep that
//! environment in application tests. Use Laravel's native error assertions,
//! such as `assert_reported::<YourError>()` and `assert_nothing_reported()`, to
//! check error handling without sending data to Flare.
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
//!   error started, like the `?` that converted the error. The whole stack trace
//!   has the address of each frame, so Flare can resolve the frames of a stripped
//!   binary with an uploaded debug file. The report of a panic always has one
//!   frame, the place of the panic.
//! - The provider finds a call of `laravel::report()` by its name on the call
//!   stack. A binary without symbols has no names, for example a build with
//!   `strip = true`. Each report of such a binary is not handled, also a report
//!   from `laravel::report()`.
//! - The provider replaces the OTLP exporter of Laravel, which the `OTEL_*`
//!   variables configure. Flare gets the spans instead.
//! - Only web requests get the user, because Laravel knows the user of the
//!   session only in the `web` middleware group.
//! - An error that the app reports before the routing, like in a global
//!   middleware after the middleware of the provider, still has the token of a
//!   reset link in its URL, because the route is not known yet.
//! - The timeline of a report shows no failed queries, and no queries on a
//!   native sqlx connection, because Laravel tells query listeners only about
//!   the other queries. The message of a failed query has the SQL.

mod command;
mod config;
mod content_lines;
mod phases;
mod queries;
mod redact;
mod registry_span;
mod report;
mod request;
mod request_lines;
mod spans;
mod sqlx_lines;
mod test_command;
mod user;
mod work_scope;

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use laravel::auth::Authenticatable;
use laravel::config::app::Environment;
use laravel::config::{Config as LaravelConfig, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;
use tracing_subscriber::Layer;
use tracing_subscriber::filter::filter_fn;

use flareapp_core::{Config, Guard, User};

pub use crate::config::Flare;
use crate::phases::PhaseMiddleware;
use crate::queries::QueryListener;
use crate::user::{FindUser, UserLookup, UserMiddleware};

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
    /// Finds the logged-in user of a web request, when the app turned on
    /// [`FlareServiceProvider::user`].
    user: Option<Arc<dyn FindUser>>,
    /// The query listener, which the `register` hook turns on and the `boot`
    /// hook registers.
    queries: QueryListener,
}

impl FlareServiceProvider {
    /// Creates the provider. The config needs a transport, because this crate has
    /// no HTTP client of its own.
    pub fn new(config: Config) -> Self {
        Self {
            config: Mutex::new(Some(config)),
            guard: Mutex::new(None),
            user: None,
            queries: QueryListener::default(),
        }
    }

    /// Adds the logged-in user to the reports of each web request. `map` turns the
    /// user of the app, of the type `U`, into the user that Flare shows. Flare
    /// counts the affected users by their id, and shows the email address or the
    /// name.
    ///
    /// ```no_run
    /// # #[derive(Clone, laravel::auth::Authenticatable)]
    /// # pub struct User { id: i64, name: String, email: String, password: Option<laravel::hash::PasswordHash>, remember_token: Option<laravel::auth::RememberToken> }
    /// # let config = flareapp_core::Config::new();
    /// use flareapp_laravel::FlareServiceProvider;
    ///
    /// let provider = FlareServiceProvider::new(config).user(|user: &User| {
    ///     flareapp_core::User::new(user.id.to_string())
    ///         .email(&user.email)
    ///         .name(&user.name)
    /// });
    /// ```
    ///
    /// A middleware in the `web` group loads the user, after Laravel starts the
    /// session. Laravel loads the user once for each request, so the middleware
    /// shares that lookup with the app. For a guest, the middleware runs no
    /// query. For a logged-in user, the middleware runs one query when the app
    /// does not load the user itself. Routes outside the `web` group, like API
    /// routes with a token guard, get no user.
    #[must_use]
    pub fn user<U, F>(mut self, map: F) -> Self
    where
        U: Authenticatable + Send + Sync + 'static,
        F: Fn(&U) -> User + Send + Sync + 'static,
    {
        self.user = Some(Arc::new(UserLookup::new(map)));

        self
    }

    /// Starts the Flare client with the config and the settings of `section`,
    /// unless a Flare client already runs. `environment` is the environment of
    /// Laravel. Returns `true` when a Flare client runs after the call.
    fn start(&self, section: &Flare, environment: &str) -> bool {
        if flareapp_core::active_client().is_none() {
            let config = self
                .config
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(config) = config {
                let guard = flareapp_core::init(section.apply(config, environment));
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
    fn config(&self, config: &mut LaravelConfig, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        app.commands().add::<test_command::FlareTest>();
        let config = app.config();
        if matches!(config.app.env, Environment::Testing) {
            return;
        }
        let environment = config.app.env.as_str().to_owned();
        let section = config.get::<Flare>().cloned().unwrap_or_default();
        if !self.start(&section, &environment) {
            return;
        }
        if section.report_queries {
            self.queries.turn_on();
        }

        let mut layer = flareapp_tracing::layer();
        if let Some(level) = section.send_logs {
            layer = layer.send_logs(level);
        }
        // The Flare layer must come first. The Flare layer stores the entry fields
        // of a span, and the two layers after the Flare layer change these fields.
        app.logging().layer(layer.with_filter(filter_fn(|metadata| {
            content_lines::allows(metadata)
                && sqlx_lines::allows(metadata)
                && request_lines::allows(metadata)
        })));
        app.logging().layer(request::RouteRedactionLayer);
        app.logging().layer(work_scope::WorkScopeLayer);
        flareapp_core::set_scope_source(work_scope::SOURCE);
        app.logging().tracer_provider(spans::tracer_provider());
        app.errors().report_all(report::report);
        let middleware = app.middleware().append(request::RequestDetailsMiddleware);
        PhaseMiddleware::register(middleware);
        if let Some(user) = &self.user {
            let user = UserMiddleware(Arc::clone(user));
            middleware.web(|web| {
                web.append(user);
            });
        }
    }

    fn boot(&self, _app: &Container) -> impl Future<Output = laravel::Result<()>> + Send {
        self.queries.listen();

        std::future::ready(Ok(()))
    }
}
