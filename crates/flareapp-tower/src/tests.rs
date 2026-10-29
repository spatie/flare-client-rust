use std::convert::Infallible;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::Waker;
use std::time::Duration;

use serde_json::json;
use tracing_subscriber::prelude::*;

use flareapp_core::{Config, Report, Request as FlareRequest, Response as FlareResponse};
use flareapp_core::{Transport, TransportError};

use super::*;

/// The tests share the global Flare client, so they run one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Default)]
struct Recorder {
    requests: Arc<Mutex<Vec<FlareRequest>>>,
}

impl Transport for Recorder {
    fn send(&self, request: &FlareRequest) -> Result<FlareResponse, TransportError> {
        self.requests.lock().unwrap().push(request.clone());
        Ok(FlareResponse::new(201))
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

/// Polls a future until it is ready. Enough for these tests, which never wait.
fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
    }
}

/// Starts Flare with a recording transport and a tracing subscriber with the Flare
/// layer, and runs `work`.
fn run<W: FnOnce()>(work: W) -> Recorder {
    let _serial: MutexGuard<'_, ()> = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
    let recorder = Recorder::default();
    let flare = flareapp_core::init(
        Config::new()
            .api_key("secret")
            .traces_sample_rate(1.0)
            .transport(recorder.clone()),
    );

    let subscriber = tracing_subscriber::registry().with(flareapp_tracing::layer());
    tracing::subscriber::with_default(subscriber, work);

    flareapp_core::flush(Duration::from_secs(2));
    drop(flare);
    recorder
}

/// A handler that reports an error while it runs, and answers with `status`.
#[derive(Debug, Clone)]
struct ReportingHandler {
    status: u16,
}

impl Service<Request<()>> for ReportingHandler {
    type Response = Response<()>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response<()>, Infallible>> + Send>>;

    fn poll_ready(&mut self, _context: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _request: Request<()>) -> Self::Future {
        let status = self.status;
        Box::pin(async move {
            let client = flareapp_core::current().unwrap();
            client.send_report(Report::new(
                "my_app::Failed",
                "failed",
                std::panic::Location::caller(),
            ));
            Ok(Response::builder().status(status).body(()).unwrap())
        })
    }
}

/// A handler that fails without a response.
#[derive(Debug, Clone)]
struct FailingHandler;

impl Service<Request<()>> for FailingHandler {
    type Response = Response<()>;
    type Error = &'static str;
    type Future = std::future::Ready<Result<Response<()>, &'static str>>;

    fn poll_ready(&mut self, _context: &mut Context<'_>) -> Poll<Result<(), &'static str>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _request: Request<()>) -> Self::Future {
        std::future::ready(Err("connection lost"))
    }
}

fn request() -> Request<()> {
    Request::builder()
        .uri("/users/7?tab=orders")
        .header("host", "shop.test")
        .header("user-agent", "curl/8.0")
        .header("authorization", "Bearer secret")
        .header(
            "traceparent",
            "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01",
        )
        .body(())
        .unwrap()
}

fn attribute<'a>(span: &'a Value, key: &str) -> Option<&'a Value> {
    span["attributes"]
        .as_array()?
        .iter()
        .find(|attribute| attribute["key"] == key)
        .map(|attribute| &attribute["value"])
}

/// Sends `request()` to a handler that reports an error and answers with `status`,
/// and returns the attributes of the error report.
fn report_attributes(status: u16) -> Value {
    let recorder = run(|| {
        let mut service = layer().layer(ReportingHandler { status });
        block_on(service.call(request())).unwrap();
    });

    recorder.bodies("/v1/errors")[0]["attributes"].clone()
}

/// Sends `request()` to a handler that reports an error and answers with `status`,
/// and returns the request's span.
fn request_span(status: u16) -> Value {
    let recorder = run(|| {
        let mut service = layer().layer(ReportingHandler { status });
        block_on(service.call(request())).unwrap();
    });

    recorder.bodies("/v1/traces")[0]["resourceSpans"][0]["scopeSpans"][0]["spans"][0].clone()
}

#[test]
fn reports_get_the_request_data() {
    let attributes = report_attributes(200);

    assert_eq!(attributes["http.request.method"], "GET");
    assert_eq!(
        attributes["url.full"],
        "http://shop.test/users/7?tab=orders"
    );
    assert_eq!(attributes["url.path"], "/users/7");
    assert_eq!(attributes["url.query"], "tab=orders");
    assert_eq!(attributes["server.address"], "shop.test");
    assert_eq!(attributes["user_agent.original"], "curl/8.0");
}

#[test]
fn reports_get_the_request_headers() {
    let attributes = report_attributes(200);

    assert_eq!(attributes["http.request.headers"]["user-agent"], "curl/8.0");
}

#[test]
fn sensitive_headers_are_redacted() {
    let attributes = report_attributes(200);

    assert_eq!(
        attributes["http.request.headers"]["authorization"],
        "<CENSORED>"
    );
}

#[test]
fn reports_get_the_url_as_web_entry_point() {
    let attributes = report_attributes(200);

    assert_eq!(attributes["flare.entry_point.type"], "web");
    assert_eq!(
        attributes["flare.entry_point.value"],
        "http://shop.test/users/7?tab=orders"
    );
}

#[test]
fn other_services_have_no_framework() {
    let attributes = report_attributes(200);

    assert!(attributes.get("flare.framework.name").is_none());
}

#[test]
fn requests_continue_the_incoming_trace() {
    let span = request_span(200);

    assert_eq!(span["traceId"], "5b8efaf69a4d3c2b1e0f6a7b8c9daebf");
    assert_eq!(span["parentSpanId"], "051a2b3c4d5e6f70");
}

#[test]
fn request_spans_are_rust_request_server_spans() {
    let span = request_span(200);

    assert_eq!(span["name"], "GET /users/7");
    assert_eq!(span["kind"], 2);
    assert_eq!(
        attribute(&span, "flare.span_type"),
        Some(&json!({ "stringValue": "rust_request" }))
    );
}

#[test]
fn request_spans_get_the_url_as_web_entry_point() {
    let span = request_span(200);

    assert_eq!(
        attribute(&span, "flare.entry_point.type"),
        Some(&json!({ "stringValue": "web" }))
    );
    assert_eq!(
        attribute(&span, "flare.entry_point.value"),
        Some(&json!({ "stringValue": "http://shop.test/users/7?tab=orders" }))
    );
}

#[test]
fn server_errors_mark_the_span_as_failed() {
    let span = request_span(500);

    assert_eq!(
        attribute(&span, "http.response.status_code"),
        Some(&json!({ "intValue": 500 }))
    );
    assert_eq!(span["status"]["code"], 2);
}

#[test]
fn reports_during_a_request_become_span_events() {
    let span = request_span(200);

    assert_eq!(span["events"][0]["name"], "Exception - my_app::Failed");
}

#[test]
fn errors_mark_the_span_as_failed() {
    let recorder = run(|| {
        let mut service = layer().layer(FailingHandler);
        assert!(block_on(service.call(request())).is_err());
    });

    let traces = recorder.bodies("/v1/traces");
    let span = &traces[0]["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
    assert_eq!(span["status"]["code"], 2);
}

#[test]
fn axum_apps_are_detected() {
    use axum::Router;
    use axum::routing::get;
    use tower::ServiceExt;

    let recorder = run(|| {
        let app: Router = Router::new()
            .route(
                "/users/{id}",
                get(|| async {
                    let client = flareapp_core::current().unwrap();
                    client.send_report(Report::new(
                        "my_app::Failed",
                        "failed",
                        std::panic::Location::caller(),
                    ));
                    "ok"
                }),
            )
            .layer(layer());

        let request = Request::builder()
            .uri("/users/7")
            .body(axum::body::Body::empty())
            .unwrap();
        block_on(app.oneshot(request)).unwrap();
    });

    let attributes = &recorder.bodies("/v1/errors")[0]["attributes"];
    assert_eq!(attributes["flare.framework.name"], "axum");

    #[cfg(feature = "axum")]
    {
        assert_eq!(attributes["http.route"], "/users/{id}");
        assert_eq!(
            attributes["flare.entry_point.handler.identifier"],
            "GET /users/{id}"
        );
        assert_eq!(attributes["flare.entry_point.handler.type"], "axum_route");
    }
}
