use std::env;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use crate::report::Report;
use crate::transport::Transport;
use crate::worker::RetryPolicy;

/// A function that runs before a report is sent. See [`Config::before_send`].
pub(crate) type BeforeSend = Arc<dyn Fn(&mut Report) -> bool + Send + Sync>;

const DEFAULT_ENDPOINT: &str = "https://ingress.flareapp.io";

/// Settings for the Flare client.
///
/// Applications usually start with the `flareapp::config!` macro, which also sets
/// the name and version of the application.
///
/// ```
/// let config = flareapp_core::Config::new()
///     .api_key("your-api-key")
///     .environment("production");
/// ```
#[derive(Clone)]
#[must_use]
pub struct Config {
    pub(crate) api_key: Option<String>,
    pub(crate) endpoint: String,
    pub(crate) service_name: Option<String>,
    pub(crate) service_version: Option<String>,
    pub(crate) environment: Option<String>,
    pub(crate) debug: bool,
    pub(crate) timeout: Duration,
    pub(crate) shutdown_timeout: Duration,
    pub(crate) queue_capacity: usize,
    pub(crate) batch_size: usize,
    pub(crate) batch_interval: Duration,
    pub(crate) transport: Option<Arc<dyn Transport>>,
    pub(crate) retry: RetryPolicy,
    pub(crate) before_send: Option<BeforeSend>,
    pub(crate) app_crates: Vec<String>,
    pub(crate) application_path: Option<String>,
    pub(crate) traces_sample_rate: f64,
    pub(crate) framework: Option<(String, Option<String>)>,
}

impl Config {
    /// Creates a config with the default settings.
    ///
    /// Reads the API key from the `FLARE_KEY` environment variable, when it is set.
    pub fn new() -> Self {
        Self {
            api_key: env::var("FLARE_KEY").ok(),
            endpoint: DEFAULT_ENDPOINT.to_owned(),
            service_name: None,
            service_version: None,
            environment: None,
            debug: false,
            timeout: Duration::from_secs(10),
            shutdown_timeout: Duration::from_secs(2),
            queue_capacity: 1024,
            batch_size: 100,
            batch_interval: Duration::from_secs(5),
            transport: None,
            retry: RetryPolicy::default(),
            before_send: None,
            app_crates: Vec::new(),
            application_path: None,
            traces_sample_rate: 0.0,
            framework: None,
        }
    }

    /// Sets the API key of your Flare project. An empty key disables Flare.
    ///
    /// Logs and traces need the private API key of your project.
    pub fn api_key<S: Into<String>>(mut self, api_key: S) -> Self {
        self.api_key = Some(api_key.into());
        self
    }

    /// Sets the URL that data is sent to. The default is `https://ingress.flareapp.io`.
    ///
    /// Logs and traces can go to any server that accepts OTLP over HTTP, for
    /// example a local OpenTelemetry Collector on `http://localhost:4318`. A slash
    /// at the end of the URL is removed.
    pub fn endpoint<S: Into<String>>(mut self, endpoint: S) -> Self {
        let mut endpoint = endpoint.into();
        endpoint.truncate(endpoint.trim_end_matches('/').len());
        self.endpoint = endpoint;
        self
    }

    /// Sets the name of your application, sent as `service.name`.
    ///
    /// Without a name, Flare receives `unknown_service:<name of the executable>`.
    pub fn service_name<S: Into<String>>(mut self, name: S) -> Self {
        self.service_name = Some(name.into());
        self
    }

    /// Sets the version of your application, sent as `service.version`.
    pub fn service_version<S: Into<String>>(mut self, version: S) -> Self {
        self.service_version = Some(version.into());
        self
    }

    /// Sets the environment your application runs in, like `production` or `staging`.
    pub fn environment<S: Into<String>>(mut self, environment: S) -> Self {
        self.environment = Some(environment.into());
        self
    }

    /// Prints what Flare does to stderr, like sent requests and errors. Turn this on
    /// while you set up Flare.
    pub fn debug(mut self, debug: bool) -> Self {
        self.debug = debug;
        self
    }

    /// Sets how long one HTTP request to Flare may take. The default is 10 seconds.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets how long the [`Guard`](crate::Guard) waits for queued data to be sent
    /// when it is dropped. The default is 2 seconds.
    pub fn shutdown_timeout(mut self, timeout: Duration) -> Self {
        self.shutdown_timeout = timeout;
        self
    }

    /// Sets how many records can wait in the queue. The default is 1024.
    ///
    /// When the queue is full, new records are dropped, so your application never
    /// waits for Flare.
    pub fn queue_capacity(mut self, capacity: usize) -> Self {
        self.queue_capacity = capacity.max(1);
        self
    }

    /// Sets the maximum number of logs or spans sent in one request. The default is 100.
    pub fn batch_size(mut self, size: usize) -> Self {
        self.batch_size = size.max(1);
        self
    }

    /// Sets how long logs and spans wait before they are sent, so they can be sent
    /// together in one request. The default is 5 seconds.
    pub fn batch_interval(mut self, interval: Duration) -> Self {
        self.batch_interval = interval;
        self
    }

    /// Replaces the HTTP client that sends data to Flare.
    ///
    /// Use this to send data with your own HTTP client, or to capture requests in
    /// tests. See [`Transport`](crate::Transport).
    pub fn transport<T: Transport>(mut self, transport: T) -> Self {
        self.transport = Some(Arc::new(transport));
        self
    }

    /// Runs `hook` before each report is sent. Return `false` to drop the report.
    ///
    /// Use it to remove sensitive data, or to skip errors you don't care about.
    ///
    /// ```
    /// let config = flareapp_core::Config::new().before_send(|report| {
    ///     report.exception_class() != "my_app::NotFound"
    /// });
    /// ```
    pub fn before_send<F>(mut self, hook: F) -> Self
    where
        F: Fn(&mut Report) -> bool + Send + Sync + 'static,
    {
        self.before_send = Some(Arc::new(hook));
        self
    }

    /// Marks the frames of a crate as application code. Use the crate name with
    /// underscores, like `my_app`. `flareapp::config!` adds your own crate.
    pub fn app_crate<S: Into<String>>(mut self, name: S) -> Self {
        self.app_crates.push(name.into());
        self
    }

    /// Sets the root folder of your application. Flare uses it to show shorter file
    /// paths. `flareapp::config!` sets it to the folder of your `Cargo.toml`.
    pub fn application_path<S: Into<String>>(mut self, path: S) -> Self {
        self.application_path = Some(path.into());
        self
    }

    /// Sets the framework the application is built on, sent as
    /// `flare.framework.name` and `flare.framework.version`. Framework
    /// integrations set this; use a lowercase name.
    pub fn framework<N: Into<String>>(mut self, name: N, version: Option<String>) -> Self {
        self.framework = Some((name.into(), version));
        self
    }

    /// Turns tracing on and sets the share of traces to send: from 0.0 (none, the
    /// default) to 1.0 (all). Flare's PHP client uses 0.1.
    ///
    /// The decision is made once per trace, at its first span. When an incoming
    /// request carries a `traceparent` header, the caller's decision wins.
    pub fn traces_sample_rate(mut self, rate: f64) -> Self {
        self.traces_sample_rate = if rate.is_nan() {
            0.0
        } else {
            rate.clamp(0.0, 1.0)
        };
        self
    }

    /// Sets the transport that `make` creates, but only when no transport is set.
    ///
    /// `make` gets the request timeout from [`Config::timeout`]. The `flareapp`
    /// crate uses this to set its default HTTP client.
    pub fn default_transport<T, F>(mut self, make: F) -> Self
    where
        T: Transport,
        F: FnOnce(Duration) -> T,
    {
        if self.transport.is_none() {
            self.transport = Some(Arc::new(make(self.timeout)));
        }
        self
    }

    #[cfg(test)]
    pub(crate) fn retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// Returns the API key, or `None` when it is missing or empty.
    pub(crate) fn api_key_if_set(&self) -> Option<&str> {
        self.api_key.as_deref().filter(|key| !key.is_empty())
    }
}

impl Default for Config {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("api_key", &self.api_key.as_ref().map(|_| "<hidden>"))
            .field("endpoint", &self.endpoint)
            .field("service_name", &self.service_name)
            .field("service_version", &self.service_version)
            .field("environment", &self.environment)
            .field("debug", &self.debug)
            .field("timeout", &self.timeout)
            .field("shutdown_timeout", &self.shutdown_timeout)
            .field("queue_capacity", &self.queue_capacity)
            .field("batch_size", &self.batch_size)
            .field("batch_interval", &self.batch_interval)
            .field("transport", &self.transport)
            .field("before_send", &self.before_send.is_some())
            .field("app_crates", &self.app_crates)
            .field("application_path", &self.application_path)
            .field("traces_sample_rate", &self.traces_sample_rate)
            .field("framework", &self.framework)
            .finish_non_exhaustive()
    }
}
