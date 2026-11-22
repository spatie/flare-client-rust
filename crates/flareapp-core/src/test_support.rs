//! Test helpers for this crate and for the integration crates.
//!
//! Only available in this crate's tests and behind the `testing` feature,
//! which integration crates turn on in their `dev-dependencies`. Not part of the
//! public API.
#![expect(
    clippy::unwrap_used,
    reason = "these helpers are only used in tests, where a panic is a clear failure"
)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;

use flareapp_otlp::{AnyValue, KeyValue, LogRecord, Severity, Span, SpanId, SpanKind, TraceId};

use crate::config::{Config, OtlpProtocol};
use crate::entry_point::EntryPoint;
use crate::scope::set_global_entry_point;
use crate::transport::{Request, Response, Transport, TransportError};

/// A fake transport for tests.
///
/// The fake transport stores every request that it gets. It answers with the
/// responses that `respond_with` and `fail_with` queued, in order. When no
/// responses are queued, it answers `201 Created`.
#[derive(Debug, Clone, Default)]
pub struct FakeTransport {
    state: Arc<Mutex<State>>,
}

#[derive(Debug, Default)]
struct State {
    requests: Vec<Request>,
    responses: VecDeque<Result<Response, String>>,
}

impl FakeTransport {
    /// Queues a response. Queued responses answer requests in order.
    pub fn respond_with(&self, response: Response) -> &Self {
        self.state.lock().unwrap().responses.push_back(Ok(response));

        self
    }

    /// Queues a failure, as if the connection broke.
    pub fn fail_with(&self, error: &str) -> &Self {
        self.state
            .lock()
            .unwrap()
            .responses
            .push_back(Err(error.to_owned()));

        self
    }

    /// Forgets all requests received so far.
    pub fn clear(&self) {
        self.state.lock().unwrap().requests.clear();
    }

    /// Returns the JSON bodies of all requests received so far whose URL ends with
    /// `path`, like `/v1/logs`.
    pub fn bodies(&self, path: &str) -> Vec<Value> {
        self.requests()
            .iter()
            .filter(|request| request.url.ends_with(path))
            .map(json)
            .collect()
    }

    /// Returns a copy of all requests received so far.
    pub fn requests(&self) -> Vec<Request> {
        self.state.lock().unwrap().requests.clone()
    }

    /// Waits until at least `count` requests have arrived, or until `timeout` has
    /// passed. Returns the requests received so far.
    pub fn wait_for_requests(&self, count: usize, timeout: Duration) -> Vec<Request> {
        let deadline = Instant::now() + timeout;

        loop {
            let requests = self.requests();
            if requests.len() >= count || Instant::now() > deadline {
                return requests;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Transport for FakeTransport {
    fn send(&self, request: &Request) -> Result<Response, TransportError> {
        let mut state = self.state.lock().unwrap();
        state.requests.push(request.clone());

        match state.responses.pop_front() {
            Some(Ok(response)) => Ok(response),
            Some(Err(error)) => Err(TransportError::new(error)),
            None => Ok(Response::new(201)),
        }
    }
}

/// Parses the JSON body of a request.
pub fn json(request: &Request) -> Value {
    serde_json::from_slice(&request.body).unwrap()
}

/// Returns an info log record with `body` as its message.
pub fn log(body: &str) -> LogRecord {
    LogRecord::new(Severity::Info, body.to_owned())
}

/// Returns a duration of `seconds` seconds.
pub fn secs(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

/// Returns the value of the attribute called `key`, if there is one.
pub fn attribute<'a>(attributes: &'a [KeyValue], key: &str) -> Option<&'a AnyValue> {
    attributes
        .iter()
        .find(|attribute| attribute.key == key)
        .map(|attribute| &attribute.value)
}

/// Returns a short span without a parent.
pub fn span() -> Span {
    Span {
        start_time_unix_nano: 1,
        end_time_unix_nano: 2,
        ..Span::new(
            TraceId::random(),
            SpanId::random(),
            "test",
            SpanKind::Internal,
        )
    }
}

/// Takes the lock that makes tests take turns. Tests share the global Flare
/// client, so a test that starts the Flare client holds this lock until the test
/// is done.
pub fn serial() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());

    SERIAL.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Removes the entry point of the app-wide scope when dropped.
#[derive(Debug)]
#[must_use]
pub struct GlobalEntryPoint;

impl Drop for GlobalEntryPoint {
    fn drop(&mut self) {
        set_global_entry_point(None);
    }
}

/// Sets the entry point of the app-wide scope, like `configure_scope` outside
/// any `with_scope`. The returned guard removes it again.
///
/// The app-wide scope is shared by all tests, so hold [`serial`] or run inside
/// [`run`] while the guard lives.
#[must_use = "dropping the guard removes the entry point again"]
pub fn global_entry_point(entry_point: EntryPoint) -> GlobalEntryPoint {
    set_global_entry_point(Some(entry_point));

    GlobalEntryPoint
}

/// Starts the Flare client with a [`FakeTransport`], runs `work`, flushes, stops
/// the Flare client, and returns the transport with everything that was sent.
///
/// The config has the API key `secret`, and sends logs and traces as JSON, so
/// tests can read them with [`FakeTransport::bodies`]. `configure` can change
/// both. Tests take turns, because they share the global client.
pub fn run<C: FnOnce(Config) -> Config, W: FnOnce()>(configure: C, work: W) -> FakeTransport {
    let config = Config::new()
        .api_key("secret")
        .otlp_protocol(OtlpProtocol::HttpJson);

    run_with(configure(config), work)
}

/// Like [`run`], for a config you made yourself, like one from `flareapp::config!`.
/// The config must have an API key. `run_with` replaces its transport with a
/// [`FakeTransport`].
pub fn run_with<W: FnOnce()>(config: Config, work: W) -> FakeTransport {
    let _serial = serial();
    let transport = FakeTransport::default();
    let flare = crate::init(config.transport(transport.clone()));

    work();

    crate::flush(Duration::from_secs(2));
    drop(flare);

    transport
}
