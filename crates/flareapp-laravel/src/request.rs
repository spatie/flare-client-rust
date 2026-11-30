//! Adds the details of each request to the span of the request and to its error
//! reports.
//!
//! Laravel makes the span of each request itself, but the span has no full URL,
//! no headers and no client IP address. A global middleware reads them from the
//! request. Laravel reports a failed request in its error boundary, which runs
//! outside the middleware of the app. So the middleware stores the details on the
//! span of the request, where the reporter finds them.

use laravel::http::{Middleware, Next, Request, Response};
use opentelemetry::trace::TraceContextExt as _;
use opentelemetry::{Array, StringValue, Value as OtelValue};
use serde_json::Value;
use tracing_opentelemetry::OpenTelemetrySpanExt as _;
use tracing_subscriber::Registry;
use tracing_subscriber::registry::LookupSpan;

use flareapp_core::Report;
use flareapp_web::RequestDetails;

use crate::FRAMEWORK;

/// The request data of one request, stored on the `tracing` span of the request.
#[derive(Debug)]
struct RequestData(Vec<(&'static str, Value)>);

/// A global middleware that adds the details of each request to its span and to
/// its error reports.
#[derive(Debug)]
pub(crate) struct RequestDetailsMiddleware;

impl Middleware for RequestDetailsMiddleware {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        if flareapp_core::active_client().is_some() {
            record(&request);
        }

        Ok(next.run(request).await)
    }
}

/// Reads the details of `request`, and stores them on the current span, which is
/// the span of the request.
fn record(request: &Request) {
    let mut details = RequestDetails {
        method: request.method().to_string(),
        framework: Some(FRAMEWORK),
        ..RequestDetails::default()
    };
    // The origin keeps the port, like `http://localhost:8000`. `Request::host`
    // drops the port.
    let origin = request.origin();
    let (scheme, host) = origin.split_once("://").unwrap_or(("http", &origin));
    let path_and_query = request
        .uri()
        .path_and_query()
        .map_or("/", |value| value.as_str());
    details.set_url(scheme.to_owned(), Some(host.to_owned()), path_and_query);
    details.read_headers(
        request
            .headers()
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_bytes())),
    );
    details.client_address = flareapp_web::client_address(request.ip());

    let attributes = details.into_attributes();
    let span = tracing::Span::current();
    set_span_attributes(&span, &attributes);
    span.with_subscriber(|(id, dispatch)| {
        if let Some(span) = dispatch
            .downcast_ref::<Registry>()
            .and_then(|registry| registry.span(id))
        {
            span.extensions_mut().replace(RequestData(attributes));
        }
    });
}

/// Adds the request data to the OpenTelemetry span of the request. Each header
/// becomes an `http.request.header.<name>` attribute with a list of values, the
/// OpenTelemetry name. Laravel already sets the method, the path and the route.
fn set_span_attributes(span: &tracing::Span, attributes: &[(&'static str, Value)]) {
    if !span.context().span().is_recording() {
        return;
    }

    for (key, value) in attributes {
        match (*key, value) {
            ("http.request.method" | "url.path" | "url.scheme", _) => {}
            ("http.request.headers", Value::Object(headers)) => {
                for (name, value) in headers {
                    if let Some(value) = value.as_str() {
                        let values = Array::String(vec![StringValue::from(value.to_owned())]);
                        span.set_attribute(
                            format!("http.request.header.{name}"),
                            OtelValue::Array(values),
                        );
                    }
                }
            }
            (key, Value::String(value)) => span.set_attribute(key, value.clone()),
            _ => {}
        }
    }
}

/// Adds the request data of the current request to `report`. Does nothing outside
/// a request.
pub(crate) fn add_request_data(report: &mut Report) {
    let attributes = tracing::Span::current()
        .with_subscriber(|(id, dispatch)| {
            let registry = dispatch.downcast_ref::<Registry>()?;

            registry.span(id)?.scope().find_map(|span| {
                span.extensions()
                    .get::<RequestData>()
                    .map(|data| data.0.clone())
            })
        })
        .flatten();

    for (key, value) in attributes.into_iter().flatten() {
        report.set_attribute(key, value);
    }
}
