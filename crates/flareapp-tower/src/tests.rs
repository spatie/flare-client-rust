use std::convert::Infallible;
use std::task::Waker;

use serde_json::{Value, json};
use tracing_subscriber::prelude::*;

use flareapp_core::Report;
use flareapp_core::test_support::{self, FakeTransport};

use super::*;

/// Polls a future until it is ready. This loop is enough for these tests, because
/// their futures never wait.
fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = Context::from_waker(Waker::noop());

    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
    }
}

/// Starts the Flare client with a recording transport and a tracing subscriber
/// with the Flare layer, and runs `work`.
fn run<W: FnOnce()>(work: W) -> FakeTransport {
    run_configured(|config| config, work)
}

/// Like [`run`], with more settings from `configure`.
fn run_configured<C, W>(configure: C, work: W) -> FakeTransport
where
    C: FnOnce(flareapp_core::Config) -> flareapp_core::Config,
    W: FnOnce(),
{
    test_support::run(
        |config| configure(config.traces_sample_rate(1.0)),
        || {
            let subscriber = tracing_subscriber::registry().with(flareapp_tracing::layer());
            tracing::subscriber::with_default(subscriber, work);
        },
    )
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

/// A handler that sets the entry point of its request, like a GraphQL server
/// that names the operation.
#[derive(Debug, Clone)]
struct EntryPointHandler;

impl Service<Request<()>> for EntryPointHandler {
    type Response = Response<()>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response<()>, Infallible>> + Send>>;

    fn poll_ready(&mut self, _context: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _request: Request<()>) -> Self::Future {
        Box::pin(async {
            flareapp_core::configure_scope(|scope| {
                scope.set_entry_point(
                    flareapp_core::EntryPoint::web("http://shop.test/graphql")
                        .handler_identifier("query GetUser"),
                );
            });

            Ok(Response::builder().status(200).body(()).unwrap())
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
        .header("x-forwarded-for", "192.0.2.1")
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

/// Returns the URL that the middleware reads from a request to `/users/7` with
/// `headers`.
fn url_with_headers(headers: &[(&str, &str)]) -> String {
    let mut request = Request::builder().uri("/users/7");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }

    request_details(&request.body(()).unwrap(), None).url
}

#[test]
fn the_url_has_the_host_and_scheme_of_the_forwarded_header() {
    let url = url_with_headers(&[
        ("host", "app.internal:8080"),
        ("forwarded", "for=192.0.2.60;proto=https;host=shop.test"),
    ]);

    assert_eq!(url, "https://shop.test/users/7");
}

#[test]
fn the_first_entry_of_the_forwarded_header_wins() {
    let url = url_with_headers(&[("forwarded", "host=\"shop.test\", host=proxy.internal")]);

    assert_eq!(url, "http://shop.test/users/7");
}

#[test]
fn the_url_has_the_host_and_scheme_of_the_x_forwarded_headers() {
    let url = url_with_headers(&[
        ("host", "app.internal:8080"),
        ("x-forwarded-host", "shop.test"),
        ("x-forwarded-proto", "https, http"),
    ]);

    assert_eq!(url, "https://shop.test/users/7");
}

#[test]
fn the_url_has_a_slash_when_the_path_is_empty() {
    let request = Request::builder()
        .uri("http://shop.test?tab=orders")
        .body(())
        .unwrap();

    let url = request_details(&request, None).url;

    assert_eq!(url, "http://shop.test/?tab=orders");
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
fn reports_without_a_route_are_listed_under_the_method_and_path() {
    let attributes = report_attributes(200);

    assert_eq!(
        attributes["flare.entry_point.handler.identifier"],
        "GET /users/7"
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
fn request_spans_are_request_server_spans() {
    let span = request_span(200);

    // Without a route, the name has no path, because a path gives every user a
    // span name of its own.
    assert_eq!(span["name"], "GET");
    assert_eq!(span["kind"], 2);
    assert_eq!(
        attribute(&span, "flare.span_type"),
        Some(&json!({ "stringValue": "request" }))
    );
}

/// Sends a `PURGE` request, a method that OpenTelemetry does not know, and returns
/// the request's span.
fn unknown_method_span() -> Value {
    let recorder = run(|| {
        let mut service = layer().layer(ReportingHandler { status: 200 });
        let request = Request::builder()
            .method("PURGE")
            .uri("/cache")
            .body(())
            .unwrap();
        block_on(service.call(request)).unwrap();
    });

    recorder.bodies("/v1/traces")[0]["resourceSpans"][0]["scopeSpans"][0]["spans"][0].clone()
}

#[test]
fn request_spans_with_an_unknown_method_are_named_http() {
    let span = unknown_method_span();

    assert_eq!(span["name"], "HTTP");
}

#[test]
fn request_spans_with_an_unknown_method_have_the_method_other() {
    let span = unknown_method_span();

    assert_eq!(
        attribute(&span, "http.request.method"),
        Some(&json!({ "stringValue": "_OTHER" }))
    );
}

#[test]
fn request_spans_with_an_unknown_method_keep_the_original_method() {
    let span = unknown_method_span();

    assert_eq!(
        attribute(&span, "http.request.method_original"),
        Some(&json!({ "stringValue": "PURGE" }))
    );
}

#[test]
fn other_services_have_no_route_or_framework_on_the_span() {
    let span = request_span(200);

    assert_eq!(
        (
            attribute(&span, "http.route"),
            attribute(&span, "flare.framework.name")
        ),
        (None, None)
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
fn request_spans_get_the_entry_point_a_handler_sets_on_the_scope() {
    let recorder = run(|| {
        let mut service = layer().layer(EntryPointHandler);
        block_on(service.call(request())).unwrap();
    });

    let span = &recorder.bodies("/v1/traces")[0]["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
    assert_eq!(
        attribute(span, "flare.entry_point.handler.identifier"),
        Some(&json!({ "stringValue": "query GetUser" }))
    );
}

#[test]
fn request_spans_without_a_route_are_listed_under_the_method_and_path() {
    let span = request_span(200);

    assert_eq!(
        attribute(&span, "flare.entry_point.handler.identifier"),
        Some(&json!({ "stringValue": "GET /users/7" }))
    );
}

#[test]
fn request_spans_get_the_user_agent() {
    let span = request_span(200);

    assert_eq!(
        attribute(&span, "user_agent.original"),
        Some(&json!({ "stringValue": "curl/8.0" }))
    );
}

#[test]
fn request_spans_get_the_request_headers() {
    let span = request_span(200);

    assert_eq!(
        attribute(&span, "http.request.header.user-agent"),
        Some(&json!({ "arrayValue": { "values": [{ "stringValue": "curl/8.0" }] } }))
    );
    assert_eq!(
        attribute(&span, "http.request.header.authorization"),
        Some(&json!({ "arrayValue": { "values": [{ "stringValue": "<CENSORED>" }] } }))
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

/// Sends a request through an axum app with a handler that reports an error, and
/// returns the attributes of the error report.
fn axum_report_attributes() -> Value {
    axum_recorder().bodies("/v1/errors")[0]["attributes"].clone()
}

/// Sends a request through an axum app with a handler that reports an error, and
/// returns what the Flare client sent.
fn axum_recorder() -> FakeTransport {
    use axum::Router;
    use axum::routing::get;
    use tower::ServiceExt;

    run(|| {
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
    })
}

#[test]
fn axum_apps_are_detected() {
    assert_eq!(axum_report_attributes()["flare.framework.name"], "axum");
}

#[test]
fn axum_apps_set_the_framework_on_the_resource() {
    let traces = axum_recorder().bodies("/v1/traces");
    let resource = &traces[0]["resourceSpans"][0]["resource"];

    assert_eq!(
        attribute(resource, "flare.framework.name"),
        Some(&json!({ "stringValue": "axum" }))
    );
}

#[test]
fn other_services_leave_the_resource_framework_empty() {
    let traces = run(|| {
        let mut service = layer().layer(ReportingHandler { status: 200 });
        block_on(service.call(request())).unwrap();
    })
    .bodies("/v1/traces");
    let resource = &traces[0]["resourceSpans"][0]["resource"];

    assert_eq!(attribute(resource, "flare.framework.name"), None);
}

#[cfg(feature = "axum")]
#[test]
fn axum_routes_become_the_http_route() {
    assert_eq!(axum_report_attributes()["http.route"], "/users/{id}");
}

#[cfg(feature = "axum")]
#[test]
fn axum_routes_become_the_entry_point_handler() {
    let attributes = axum_report_attributes();

    assert_eq!(
        attributes["flare.entry_point.handler.identifier"],
        "GET /users/{id}"
    );
    assert_eq!(attributes["flare.entry_point.handler.type"], "axum_route");
}

/// Sends `request()` from the client `192.0.2.1`, as axum's `ConnectInfo` gives
/// it, and returns what the Flare client sent.
#[cfg(feature = "axum")]
fn send_from_client(censor_client_ips: bool) -> FakeTransport {
    run_configured(
        |config| config.censor_client_ips(censor_client_ips),
        || {
            let mut request = request();
            request.extensions_mut().insert(axum::extract::ConnectInfo(
                std::net::SocketAddr::from(([192, 0, 2, 1], 51234)),
            ));
            let mut service = layer().layer(ReportingHandler { status: 200 });
            block_on(service.call(request)).unwrap();
        },
    )
}

#[cfg(feature = "axum")]
#[test]
fn axum_connect_info_becomes_the_client_address() {
    let recorder = send_from_client(false);

    let report = &recorder.bodies("/v1/errors")[0]["attributes"];
    assert_eq!(report["client.address"], "192.0.2.1");
    let traces = recorder.bodies("/v1/traces");
    let span = &traces[0]["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
    assert_eq!(
        attribute(span, "client.address"),
        Some(&json!({ "stringValue": "192.0.2.1" }))
    );
}

#[cfg(feature = "axum")]
#[test]
fn client_addresses_can_be_censored() {
    let recorder = send_from_client(true);

    let report = &recorder.bodies("/v1/errors")[0]["attributes"];
    assert!(report.get("client.address").is_none());
    assert_eq!(
        report["http.request.headers"]["x-forwarded-for"],
        "<CENSORED>"
    );
    let traces = recorder.bodies("/v1/traces");
    let span = &traces[0]["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
    assert_eq!(attribute(span, "client.address"), None);
}
