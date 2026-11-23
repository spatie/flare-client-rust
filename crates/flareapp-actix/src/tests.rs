use std::fmt;

use actix_web::http::Method;
use actix_web::test as actix_test;
use actix_web::{App, HttpResponse, ResponseError, web};
use serde_json::{Value, json};

use flareapp_core::test_support::{self, FakeTransport, json_attribute, string_value};

use super::*;

/// Starts the Flare client with a recording transport and a tracing subscriber
/// with the Flare layer, and runs `work` on an actix runtime.
fn run<W, F>(work: W) -> FakeTransport
where
    W: FnOnce() -> F,
    F: Future<Output = ()>,
{
    test_support::run_traced(
        flareapp_tracing::layer(),
        |config| config,
        || {
            actix_web::rt::System::new().block_on(work());
        },
    )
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

/// Sends a `method` request for `path` from the client `192.0.2.1` through an app
/// with `middleware`.
fn send(middleware: Middleware, method: Method, path: &str) -> FakeTransport {
    let path = path.to_owned();

    run(|| async move {
        let app = actix_test::init_service(
            App::new()
                .wrap(middleware)
                .route("/users/{id}", web::get().to(show_user))
                .route("/orders/{id}/pay", web::post().to(pay))
                .route("/orders/{id}", web::get().to(find_order))
                .route("/exports", web::get().to(export_orders)),
        )
        .await;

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

/// Sends a `GET` request for `path` to a handler that reports an error, and
/// returns the attributes of the error report.
fn report_attributes(path: &str) -> Value {
    send(middleware(), Method::GET, path).bodies("/v1/errors")[0]["attributes"].clone()
}

/// Sends a `method` request for `path`, and returns the request's span.
fn request_span(method: Method, path: &str) -> Value {
    send(middleware(), method, path).spans().remove(0)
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
    let attributes = report_attributes("/users/7?tab=orders");

    insta::assert_json_snapshot!(request_data(&attributes));
}

#[test]
fn reports_of_a_url_with_an_empty_query_have_no_query() {
    let attributes = report_attributes("/users/7?");

    assert_eq!(attributes.get("url.query"), None);
}

#[test]
fn request_spans_of_a_url_without_a_path_get_a_slash() {
    let span = request_span(Method::GET, "http://shop.test?tab=orders");

    assert_eq!(json_attribute(&span, "url.path"), Some(&string_value("/")));
    assert_eq!(
        json_attribute(&span, "url.full"),
        Some(&string_value("http://shop.test/?tab=orders"))
    );
}

#[test]
fn the_resource_gets_the_framework() {
    let traces = send(middleware(), Method::GET, "/users/7").bodies("/v1/traces");
    let resource = &traces[0]["resourceSpans"][0]["resource"];

    assert_eq!(
        json_attribute(resource, "flare.framework.name"),
        Some(&string_value("actix"))
    );
}

#[test]
fn reports_get_the_request_headers() {
    let attributes = report_attributes("/users/7");

    assert_eq!(attributes["http.request.headers"]["user-agent"], "curl/8.0");
}

#[test]
fn reports_get_the_route_as_the_entry_point_handler() {
    let attributes = report_attributes("/users/7");

    assert_eq!(
        (
            &attributes["flare.entry_point.handler.identifier"],
            &attributes["flare.entry_point.handler.type"]
        ),
        (&json!("GET /users/{id}"), &json!("actix_route"))
    );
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
    let span = request_span(Method::GET, "/users/7");

    assert_eq!(span["traceId"], "5b8efaf69a4d3c2b1e0f6a7b8c9daebf");
}

#[test]
fn server_errors_are_reported() {
    let reports = send(middleware(), Method::POST, "/orders/7/pay").bodies("/v1/errors");

    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["exceptionClass"], "PaymentFailed");
    assert_eq!(reports[0]["message"], "payment for order 7 failed");
    assert_eq!(reports[0]["attributes"]["url.path"], "/orders/7/pay");
}

#[test]
fn io_errors_of_handlers_are_named_after_their_std_type() {
    let reports = send(middleware(), Method::GET, "/exports").bodies("/v1/errors");

    let class = reports[0]["exceptionClass"].as_str().unwrap();
    assert!(class.ends_with("io::error::Error"), "{class}");
}

#[test]
fn request_spans_get_the_response_status() {
    let span = request_span(Method::POST, "/orders/7/pay");

    assert_eq!(
        json_attribute(&span, "http.response.status_code"),
        Some(&json!({ "intValue": 500 }))
    );
}

#[test]
fn server_error_reports_become_span_events() {
    let span = request_span(Method::POST, "/orders/7/pay");

    assert_eq!(span["events"][0]["name"], "Exception - PaymentFailed");
}

#[test]
fn client_errors_are_not_reported() {
    let recorder = send(middleware(), Method::GET, "/orders/7");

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
    let recorder = run(|| async {
        let app = actix_test::init_service(
            App::new()
                .wrap(actix_web::middleware::from_fn(refuse))
                .wrap(middleware())
                .route("/users/{id}", web::get().to(show_user)),
        )
        .await;
        let request = actix_test::TestRequest::get().uri("/users/7").to_request();
        let _ = actix_test::try_call_service(&app, request).await;
    });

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
    let recorder = send(
        middleware().report_server_errors(false),
        Method::POST,
        "/orders/7/pay",
    );

    assert_eq!(recorder.bodies("/v1/errors"), Vec::<Value>::new());
}

#[test]
fn the_scope_changes_of_an_inner_middleware_stay_in_the_request() {
    let transport = run(|| async {
        let app = actix_test::init_service(
            App::new()
                .wrap_fn(|request, service| {
                    flareapp_core::configure_scope(|scope| {
                        scope.set_user(flareapp_core::User::new("7"));
                    });

                    service.call(request)
                })
                .wrap(middleware())
                .route("/users/{id}", web::get().to(show_user)),
        )
        .await;

        let request = actix_test::TestRequest::get().uri("/users/7").to_request();
        actix_test::call_service(&app, request).await;
        show_user().await;
    });

    let reports = transport.bodies("/v1/errors");
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0]["attributes"]["user.id"], "7");
    assert_eq!(reports[1]["attributes"].get("user.id"), None);
}
