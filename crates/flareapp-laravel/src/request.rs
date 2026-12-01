//! Adds the details of each request to the span of the request and to its error
//! reports.
//!
//! Laravel makes the span of each request itself, but the span has no full URL,
//! no headers and no client IP address. A global middleware reads them from the
//! request. Laravel reports a failed request in its error boundary, which runs
//! outside the middleware of the app. So the middleware stores the details on the
//! span of the request, where the reporter finds them. The middleware also gives
//! the entry point of the request the full URL and the framework.

use std::fmt;

use laravel::http::{Middleware, Next, Request, Response};
use opentelemetry::trace::TraceContextExt as _;
use opentelemetry::{Array, StringValue, Value as OtelValue};
use serde_json::Value;
use tracing::Subscriber;
use tracing::field::{Field, Visit};
use tracing::span::{Id, Record};
use tracing_opentelemetry::OpenTelemetrySpanExt as _;
use tracing_subscriber::Registry;
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::{LookupSpan, SpanRef};

use flareapp_core::{EntryFields, Report, SpanEntryPoint};
use flareapp_web::RequestDetails;

use crate::{FRAMEWORK, redact};

/// The request data of one request, stored on the `tracing` span of the request.
#[derive(Debug)]
struct RequestData(Vec<(&'static str, Value)>);

/// A `tracing` layer that redacts the secrets in the URL of a request, when
/// Laravel records the route of the request.
///
/// The global middleware runs before the routing, so the middleware cannot know
/// which segment of the path is a secret. Laravel records `http.route` on the
/// span of the request during the routing. The layer then redacts the request
/// data and the entry point that the middleware stored. See [`redact`].
#[derive(Debug)]
pub(crate) struct RouteRedactionLayer;

impl<S> Layer<S> for RouteRedactionLayer
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        let mut route = RouteVisitor(None);
        values.record(&mut route);
        let Some(route) = route.0.filter(|route| redact::has_secret(route)) else {
            return;
        };
        if let Some(span) = ctx.span(id) {
            redact_span(&span, &route);
        }
    }
}

/// Reads the value of the field `http.route`.
struct RouteVisitor(Option<String>);

impl Visit for RouteVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "http.route" {
            self.0 = Some(value.to_owned());
        }
    }

    fn record_debug(&mut self, _field: &Field, _value: &dyn fmt::Debug) {}
}

/// Redacts the URL in the request data and in the entry point of `span`, for the
/// route `route`.
fn redact_span<S>(span: &SpanRef<'_, S>, route: &str)
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    let mut redacted = EntryFields::default();
    {
        let mut extensions = span.extensions_mut();
        let Some(data) = extensions.get_mut::<RequestData>() else {
            return;
        };
        for (key, value) in &mut data.0 {
            let Value::String(text) = value else {
                continue;
            };
            match *key {
                "url.path" => *text = redact::redact_path(route, text),
                "url.query" => *text = redact::redact_query(route, text),
                "url.full" => *text = redact::redact_url(route, text),
                _ => continue,
            }
            if matches!(*key, "url.path" | "url.full") {
                redacted.set(key, || text.clone());
            }
        }
    }

    let mut extensions = span.extensions_mut();
    let Some(fields) = extensions.get_mut::<EntryFields>() else {
        return;
    };
    fields.merge(redacted);
    match fields.entry_point() {
        Some(entry_point) => {
            extensions.replace(SpanEntryPoint(entry_point));
        }
        None => {
            extensions.remove::<SpanEntryPoint>();
        }
    }
}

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
    add_entry_fields(&span, &attributes);
    span.with_subscriber(|(id, dispatch)| {
        if let Some(span) = dispatch
            .downcast_ref::<Registry>()
            .and_then(|registry| registry.span(id))
        {
            span.extensions_mut().replace(RequestData(attributes));
        }
    });
}

/// Adds the redacted full URL and the framework to the entry point of the request.
/// Reports and logs inside the request get that entry point.
///
/// The `tracing` span of Laravel has `url.path`, and gets `http.route` during the
/// routing, but the span has no field for the full URL or the framework. With
/// these two values, the entry point has the full URL as its value. When Laravel
/// records the route, the entry point also gets the handler type
/// `laravel_route`, like `axum_route` for axum.
fn add_entry_fields(span: &tracing::Span, attributes: &[(&'static str, Value)]) {
    let url = attributes
        .iter()
        .find_map(|(key, value)| match (*key, value) {
            ("url.full", Value::String(url)) => Some(("url.full", url.as_str())),
            _ => None,
        });

    flareapp_tracing::add_entry_fields(
        span,
        url.into_iter().chain([("flare.framework.name", FRAMEWORK)]),
    );
}

/// Adds the request data to the OpenTelemetry span of the request. Each header
/// becomes an `http.request.header.<name>` attribute with a list of values, the
/// OpenTelemetry name. A whole number, like `server.port`, becomes an int
/// attribute.
///
/// Laravel already sets the method, the path, the scheme and the route. The span
/// does not get `flare.framework.name`, because Flare maps the spans of Laravel
/// itself. The resource and the error reports still name the framework.
fn set_span_attributes(span: &tracing::Span, attributes: &[(&'static str, Value)]) {
    if !span.context().span().is_recording() {
        return;
    }

    for (key, value) in attributes {
        match (*key, value) {
            ("http.request.method" | "url.path" | "url.scheme" | "flare.framework.name", _) => {}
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
            (key, Value::Number(number)) => {
                if let Some(number) = number.as_i64() {
                    span.set_attribute(key, number);
                }
            }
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
