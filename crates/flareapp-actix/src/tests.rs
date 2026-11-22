use std::fmt;

use actix_web::test as actix_test;
use actix_web::{App, HttpResponse, ResponseError, web};
use serde_json::{Value, json};

use flareapp_core::test_support::{self, FakeTransport, json_attribute, string_value};

use super::*;

/// Starts the Flare client with a recording transport and a tracing subscriber
/// with the Flare layer, and runs `work` on an actix runtime. `configure` adds
/// more settings.
fn run<C, W, F>(configure: C, work: W) -> FakeTransport
where
    C: FnOnce(flareapp_core::Config) -> flareapp_core::Config,
    W: FnOnce() -> F,
    F: Future<Output = ()>,
{
    test_support::run_traced(flareapp_tracing::layer(), configure, || {
        actix_web::rt::System::new().block_on(work());
    })
}

/// An error of the app, which actix turns into a 500 response.
#[derive(Debug)]
struct PaymentFailed {
    order_id: u32,
}

impl fmt::Display for PaymentFailed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "payment for order {} failed", self.order_id)
    }
}

impl ResponseError for PaymentFailed {}

/// Reports an error while it handles the request, and answers with 200.
async fn show_user() -> HttpResponse {
    let client = flareapp_core::current().unwrap();
    client.send_report(Report::new("my_app::Failed", "failed", Location::caller()));

    HttpResponse::Ok().finish()
}

async fn pay() -> Result<HttpResponse, Error> {
    Err(PaymentFailed { order_id: 7 }.into())
}

async fn find_order() -> Result<HttpResponse, Error> {
    Err(actix_web::error::ErrorNotFound("no such order"))
}

/// Fails with an I/O error, which actix turns into a 500 response.
async fn export_orders() -> Result<HttpResponse, Error> {
    Err(io::Error::other("disk full").into())
}

/// Sends a request for `path` through an app with the middleware.
fn send(middleware: Middleware, path: &str) -> FakeTransport {
    send_configured(|config| config, middleware, path)
}

/// Like [`send`], with more settings from `configure`. The request comes from the
/// client `192.0.2.1`.
fn send_configured<C>(configure: C, middleware: Middleware, path: &str) -> FakeTransport
where
    C: FnOnce(flareapp_core::Config) -> flareapp_core::Config,
{
    let path = path.to_owned();

    run(configure, || async move {
        let app = actix_test::init_service(
            App::new()
                .wrap(middleware)
                .route("/users/{id}", web::get().to(show_user))
                .route("/orders/{id}/pay", web::post().to(pay))
                .route("/orders/{id}", web::get().to(find_order))
                .route("/exports", web::get().to(export_orders)),
        )
        .await;

        let method = if path.ends_with("/pay") {
            actix_web::http::Method::POST
        } else {
            actix_web::http::Method::GET
        };
        let request = actix_test::TestRequest::default()
            .method(method)
            .uri(&path)
            .peer_addr(std::net::SocketAddr::from(([192, 0, 2, 1], 51234)))
            .insert_header(("host", "shop.test"))
            .insert_header(("user-agent", "curl/8.0"))
            .insert_header(("authorization", "Bearer secret"))
            .insert_header(("x-forwarded-for", "192.0.2.1"))
            .insert_header((
                "traceparent",
                "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01",
            ))
            .to_request();
        actix_test::call_service(&app, request).await;
    })
}

fn report_attributes(path: &str) -> Value {
    send(middleware(), path).bodies("/v1/errors")[0]["attributes"].clone()
}

fn request_span(path: &str) -> Value {
    send(middleware(), path).spans().remove(0)
}

#[test]
fn reports_get_the_request_data() {
    let attributes = report_attributes("/users/7?tab=orders");

    assert_eq!(attributes["http.request.method"], "GET");
    assert_eq!(
        attributes["url.full"],
        "http://shop.test/users/7?tab=orders"
    );
    assert_eq!(attributes["url.path"], "/users/7");
    assert_eq!(attributes["url.query"], "tab=orders");
    assert_eq!(attributes["server.address"], "shop.test");
    assert_eq!(attributes["user_agent.original"], "curl/8.0");
    assert_eq!(attributes["http.route"], "/users/{id}");
    assert_eq!(attributes["client.address"], "192.0.2.1");
}

#[test]
fn reports_of_a_url_with_an_empty_query_have_no_query() {
    let attributes = report_attributes("/users/7?");

    assert_eq!(attributes.get("url.query"), None);
}

#[test]
fn the_resource_gets_the_framework() {
    let traces = send(middleware(), "/users/7").bodies("/v1/traces");
    let resource = &traces[0]["resourceSpans"][0]["resource"];

    assert_eq!(
        json_attribute(resource, "flare.framework.name"),
        Some(&string_value("actix"))
    );
}

#[test]
fn request_spans_get_the_client_data() {
    let span = request_span("/users/7");

    assert_eq!(
        json_attribute(&span, "user_agent.original"),
        Some(&string_value("curl/8.0"))
    );
    assert_eq!(
        json_attribute(&span, "client.address"),
        Some(&string_value("192.0.2.1"))
    );
}

#[test]
fn request_spans_get_the_request_headers() {
    let span = request_span("/users/7");

    assert_eq!(
        json_attribute(&span, "http.request.header.user-agent"),
        Some(&json!({ "arrayValue": { "values": [string_value("curl/8.0")] } }))
    );
    assert_eq!(
        json_attribute(&span, "http.request.header.authorization"),
        Some(&json!({ "arrayValue": { "values": [string_value("<CENSORED>")] } }))
    );
}

#[test]
fn client_addresses_can_be_censored() {
    let recorder = send_configured(
        |config| config.censor_client_ips(true),
        middleware(),
        "/users/7",
    );

    let report = &recorder.bodies("/v1/errors")[0]["attributes"];
    assert!(report.get("client.address").is_none());
    assert_eq!(
        report["http.request.headers"]["x-forwarded-for"],
        "<CENSORED>"
    );
    let spans = recorder.spans();
    let span = &spans[0];
    assert_eq!(json_attribute(span, "client.address"), None);
    assert_eq!(
        json_attribute(span, "http.request.header.x-forwarded-for"),
        Some(&json!({ "arrayValue": { "values": [string_value("<CENSORED>")] } }))
    );
}

#[test]
fn client_ip_headers_are_sent_without_censoring() {
    let attributes = report_attributes("/users/7");

    assert_eq!(
        attributes["http.request.headers"]["x-forwarded-for"],
        "192.0.2.1"
    );
}

#[test]
fn signed_url_parameters_are_redacted() {
    let attributes = report_attributes("/users/7?sig=secret&tab=orders");

    assert_eq!(
        attributes["url.full"],
        "http://shop.test/users/7?sig=REDACTED&tab=orders"
    );
    assert_eq!(attributes["url.query"], "sig=REDACTED&tab=orders");
    assert_eq!(
        attributes["flare.entry_point.value"],
        "http://shop.test/users/7?sig=REDACTED&tab=orders"
    );
}

#[test]
fn request_spans_get_the_redacted_url() {
    let span = request_span("/users/7?sig=secret&tab=orders");

    assert_eq!(
        json_attribute(&span, "url.full"),
        Some(&string_value(
            "http://shop.test/users/7?sig=REDACTED&tab=orders"
        ))
    );
}

#[test]
fn sensitive_headers_are_redacted() {
    let attributes = report_attributes("/users/7");

    assert_eq!(
        attributes["http.request.headers"]["authorization"],
        "<CENSORED>"
    );
    assert_eq!(attributes["http.request.headers"]["user-agent"], "curl/8.0");
}

#[test]
fn reports_get_the_route_as_web_entry_point() {
    let attributes = report_attributes("/users/7");

    assert_eq!(attributes["flare.entry_point.type"], "web");
    assert_eq!(
        attributes["flare.entry_point.value"],
        "http://shop.test/users/7"
    );
    assert_eq!(
        attributes["flare.entry_point.handler.identifier"],
        "GET /users/{id}"
    );
    assert_eq!(attributes["flare.entry_point.handler.type"], "actix_route");
}

#[test]
fn reports_get_the_framework() {
    assert_eq!(
        report_attributes("/users/7")["flare.framework.name"],
        "actix"
    );
}

#[test]
fn requests_continue_the_incoming_trace() {
    let span = request_span("/users/7");

    assert_eq!(span["traceId"], "5b8efaf69a4d3c2b1e0f6a7b8c9daebf");
    assert_eq!(span["parentSpanId"], "051a2b3c4d5e6f70");
}

#[test]
fn request_spans_are_request_server_spans() {
    let span = request_span("/users/7");

    assert_eq!(span["name"], "GET /users/{id}");
    assert_eq!(span["kind"], 2);
    assert_eq!(
        json_attribute(&span, "flare.span_type"),
        Some(&string_value("request"))
    );
    assert_eq!(
        json_attribute(&span, "http.route"),
        Some(&string_value("/users/{id}"))
    );
    assert_eq!(
        json_attribute(&span, "http.response.status_code"),
        Some(&json!({ "intValue": 200 }))
    );
}

#[test]
fn server_errors_are_reported() {
    let reports = send(middleware(), "/orders/7/pay").bodies("/v1/errors");

    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["exceptionClass"], "PaymentFailed");
    assert_eq!(reports[0]["message"], "payment for order 7 failed");
    assert_eq!(reports[0]["attributes"]["url.path"], "/orders/7/pay");
}

#[test]
fn io_errors_of_handlers_are_named_after_their_std_type() {
    let reports = send(middleware(), "/exports").bodies("/v1/errors");

    let class = reports[0]["exceptionClass"].as_str().unwrap();
    assert!(class.ends_with("io::error::Error"), "{class}");
}

#[test]
fn server_errors_mark_the_span_as_failed() {
    let span = request_span("/orders/7/pay");

    assert_eq!(
        json_attribute(&span, "http.response.status_code"),
        Some(&json!({ "intValue": 500 }))
    );
    assert_eq!(span["status"]["code"], 2);
}

#[test]
fn server_error_reports_become_span_events() {
    let span = request_span("/orders/7/pay");

    assert_eq!(span["events"][0]["name"], "Exception - PaymentFailed");
}

#[test]
fn client_errors_are_not_reported() {
    let recorder = send(middleware(), "/orders/7");

    assert_eq!(recorder.bodies("/v1/errors"), Vec::<Value>::new());
}

/// A middleware inside the Flare middleware that refuses every request.
async fn refuse(
    _request: ServiceRequest,
    _next: actix_web::middleware::Next<actix_web::body::BoxBody>,
) -> Result<ServiceResponse<actix_web::body::BoxBody>, Error> {
    Err(actix_web::error::ErrorUnauthorized("no token"))
}

#[test]
fn client_errors_of_inner_middleware_leave_the_span_status_unset() {
    let recorder = run(
        |config| config,
        || async {
            let app = actix_test::init_service(
                App::new()
                    .wrap(actix_web::middleware::from_fn(refuse))
                    .wrap(middleware())
                    .route("/users/{id}", web::get().to(show_user)),
            )
            .await;
            let request = actix_test::TestRequest::get().uri("/users/7").to_request();
            let _ = actix_test::try_call_service(&app, request).await;
        },
    );

    let spans = recorder.spans();
    let span = &spans[0];
    assert_eq!(
        json_attribute(span, "http.response.status_code"),
        Some(&json!({ "intValue": 401 }))
    );
    assert_eq!(span["status"]["code"], 0);
}

#[test]
fn reporting_server_errors_can_be_turned_off() {
    let recorder = send(middleware().report_server_errors(false), "/orders/7/pay");

    assert_eq!(recorder.bodies("/v1/errors"), Vec::<Value>::new());
}
