use std::convert::Infallible;
use std::panic::Location;

use serde_json::{Value, json};
use tower::service_fn;

use flareapp_core::Report;
use flareapp_core::test_support::{self, FakeTransport, block_on, json_attribute, string_value};

use super::*;

/// Starts the Flare client with a recording transport and a tracing subscriber
/// with the Flare layer, and runs `work`.
fn run<W: FnOnce()>(work: W) -> FakeTransport {
    test_support::run_traced(flareapp_tracing::layer(), |config| config, work)
}

/// Sends an error report, like a handler that failed.
fn report_error() {
    let client = flareapp_core::current().unwrap();
    client.send_report(Report::new("my_app::Failed", "failed", Location::caller()));
}

/// Reports an error while it handles a request, and answers with `status`.
#[expect(
    clippy::unused_async,
    reason = "the report must wait for the poll, when the middleware has set the scope of the request"
)]
async fn report_and_answer(status: u16) -> Result<Response<()>, Infallible> {
    report_error();

    Ok(Response::builder().status(status).body(()).unwrap())
}

/// Sets the entry point of its request, like a GraphQL server that names the
/// operation.
async fn set_entry_point(_request: Request<()>) -> Result<Response<()>, Infallible> {
    flareapp_core::configure_scope(|scope| {
        scope.set_entry_point(
            flareapp_core::EntryPoint::web("http://shop.test/graphql")
                .handler_identifier("query GetUser"),
        );
    });

    Ok(Response::new(()))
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

/// Sends `request()` through the middleware to `handler`, and returns what the
/// Flare client sent.
fn send<H, F>(handler: H) -> FakeTransport
where
    H: FnMut(Request<()>) -> F,
    F: Future<Output = Result<Response<()>, Infallible>>,
{
    send_request(handler, request())
}

/// Like [`send`], for `request` instead of `request()`.
fn send_request<H, F>(handler: H, request: Request<()>) -> FakeTransport
where
    H: FnMut(Request<()>) -> F,
    F: Future<Output = Result<Response<()>, Infallible>>,
{
    run(|| {
        let mut service = layer().layer(service_fn(handler));
        block_on(service.call(request)).unwrap();
    })
}

/// Sends `request()` to a handler that reports an error and answers with 200, and
/// returns the attributes of the error report.
fn report_attributes() -> Value {
    send(|_| report_and_answer(200)).bodies("/v1/errors")[0]["attributes"].clone()
}

/// Sends `request()` to a handler that reports an error and answers with `status`,
/// and returns the request's span.
fn request_span(status: u16) -> Value {
    send(|_| report_and_answer(status)).spans().remove(0)
}

/// The prefixes of the report attributes that hold the request data, like
/// `url.full`.
const REQUEST_DATA: &[&str] = &["http.", "url.", "server.", "user_agent.", "client."];

/// Returns the attributes of a report that hold the request data, for a
/// snapshot. The other attributes describe the process and the machine, which
/// differ from one computer to the next.
fn request_data(attributes: &Value) -> Value {
    let data = attributes
        .as_object()
        .unwrap()
        .iter()
        .filter(|(key, _)| REQUEST_DATA.iter().any(|prefix| key.starts_with(prefix)))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();

    Value::Object(data)
}

#[test]
fn reports_get_the_request_data() {
    let attributes = report_attributes();

    insta::assert_json_snapshot!(request_data(&attributes));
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

    let details = request_details(&request, None);

    assert_eq!(details.url, "http://shop.test/?tab=orders");
    assert_eq!(details.path, "/");
}

#[test]
fn reports_get_the_request_headers() {
    let attributes = report_attributes();

    assert_eq!(attributes["http.request.headers"]["user-agent"], "curl/8.0");
}

#[test]
fn other_services_have_no_framework() {
    let attributes = report_attributes();

    assert_eq!(attributes.get("flare.framework.name"), None);
}

#[test]
fn requests_continue_the_incoming_trace() {
    let span = request_span(200);

    assert_eq!(span["traceId"], "5b8efaf69a4d3c2b1e0f6a7b8c9daebf");
}

#[test]
fn other_services_have_no_route_or_framework_on_the_span() {
    let span = request_span(200);

    assert_eq!(
        (
            json_attribute(&span, "http.route"),
            json_attribute(&span, "flare.framework.name")
        ),
        (None, None)
    );
}

#[test]
fn request_spans_get_the_entry_point_a_handler_sets_on_the_scope() {
    let span = &send(set_entry_point).spans()[0];

    assert_eq!(
        json_attribute(span, "flare.entry_point.handler.identifier"),
        Some(&string_value("query GetUser"))
    );
}

#[test]
fn request_spans_get_the_response_status() {
    let span = request_span(500);

    assert_eq!(
        json_attribute(&span, "http.response.status_code"),
        Some(&json!({ "intValue": 500 }))
    );
}

#[test]
fn reports_during_a_request_become_span_events() {
    let span = request_span(200);

    assert_eq!(span["events"][0]["name"], "Exception - my_app::Failed");
}

#[test]
fn errors_mark_the_span_as_failed() {
    let recorder = run(|| {
        let handler = service_fn(|_| async { Err::<Response<()>, _>("connection lost") });
        let result = block_on(layer().layer(handler).call(request()));
        assert_eq!(result.err(), Some("connection lost"));
    });

    assert_eq!(recorder.spans()[0]["status"]["code"], 2);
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
                    report_error();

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
        json_attribute(resource, "flare.framework.name"),
        Some(&string_value("axum"))
    );
}

#[test]
fn other_services_leave_the_resource_framework_empty() {
    let traces = send(|_| report_and_answer(200)).bodies("/v1/traces");
    let resource = &traces[0]["resourceSpans"][0]["resource"];

    assert_eq!(json_attribute(resource, "flare.framework.name"), None);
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

#[cfg(feature = "axum")]
#[test]
fn axum_connect_info_becomes_the_client_address() {
    let mut request = request();
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [192, 0, 2, 1],
            51234,
        ))));

    let recorder = send_request(|_| report_and_answer(200), request);

    let report = &recorder.bodies("/v1/errors")[0]["attributes"];
    assert_eq!(report["client.address"], "192.0.2.1");
}

#[test]
fn reports_of_a_url_with_an_empty_query_have_no_query() {
    let request = Request::builder()
        .uri("/users/7?")
        .header("host", "shop.test")
        .body(())
        .unwrap();

    let transport = send_request(|_| report_and_answer(200), request);

    let attributes = &transport.bodies("/v1/errors")[0]["attributes"];
    assert_eq!(attributes.get("url.query"), None);
}

#[test]
fn the_scope_changes_of_the_inner_call_stay_in_the_request() {
    let transport = run(|| {
        let inner = service_fn(|_request: Request<()>| {
            flareapp_core::configure_scope(|scope| scope.set_user(flareapp_core::User::new("7")));

            report_and_answer(200)
        });
        let mut service = layer().layer(inner);
        block_on(service.call(request())).unwrap();
        report_error();
    });

    let reports = transport.bodies("/v1/errors");
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0]["attributes"]["user.id"], "7");
    assert_eq!(reports[1]["attributes"].get("user.id"), None);
}
