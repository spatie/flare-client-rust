//! What the Flare web integrations share: the request data that goes on the
//! scope of a request, and the root span of a request.
//!
//! `flareapp-tower` and `flareapp-actix` use this crate, so both send the same
//! attributes. Applications don't need it.
//!
//! Sensitive headers are redacted: `Authorization`, `Cookie`, `Set-Cookie`,
//! `API-KEY`, `X-CSRF-TOKEN` and `X-XSRF-TOKEN`.

use std::net::IpAddr;

use serde_json::{Map, Value};
use tracing::Span;
use tracing::field::Empty;

use flareapp_core::{EntryPoint, Scope};
use flareapp_otlp::{AnyValue, ArrayValue};
use flareapp_tracing::SpanExt;

/// Headers whose values are replaced with `<CENSORED>`. The same defaults as the
/// PHP client.
const REDACTED_HEADERS: &[&str] = &[
    "authorization",
    "cookie",
    "set-cookie",
    "api-key",
    "x-csrf-token",
    "x-xsrf-token",
];

/// The parts of a request that Flare sends. A web integration reads them from
/// its framework's request type.
#[derive(Debug, Clone, Default)]
pub struct RequestDetails {
    /// The HTTP method, like `GET`.
    pub method: String,
    /// The whole URL, like `https://shop.test/users/7?tab=orders`. Only the path
    /// and query when the host is unknown.
    pub url: String,
    /// The path, like `/users/7`.
    pub path: String,
    /// The query string without the `?`, like `tab=orders`.
    pub query: Option<String>,
    /// `http` or `https`.
    pub scheme: String,
    /// The host, from the URL or the `Host` header.
    pub host: Option<String>,
    /// The route pattern that matched, like `/users/{id}`.
    pub route: Option<String>,
    /// The `User-Agent` header.
    pub user_agent: Option<String>,
    /// The IP address of the client, from [`client_address`]. `None` when it is
    /// unknown or censored.
    pub client_address: Option<String>,
    /// The `traceparent` header of a caller that continues its trace.
    pub traceparent: Option<String>,
    /// All headers, from [`redact_headers`].
    pub headers: Map<String, Value>,
    /// The framework that handles the request, like `axum` or `actix`.
    pub framework: Option<&'static str>,
}

impl RequestDetails {
    /// Returns the scope of the request: the request data as attributes, and a
    /// `web` entry point with the URL.
    ///
    /// When both the route and the framework are known, the entry point also gets
    /// the route as its handler, like `GET /users/{id}`, with the handler type
    /// `<framework>_route`, like `axum_route`.
    pub fn into_scope(self) -> Scope {
        let mut entry_point = EntryPoint::web(self.url.clone());
        if let (Some(route), Some(framework)) = (&self.route, self.framework) {
            entry_point = entry_point
                .handler_identifier(format!("{} {route}", self.method))
                .handler_type(format!("{framework}_route"));
        }

        let mut scope = Scope::default();
        scope.set_entry_point(entry_point);
        scope.set_attribute("http.request.method", self.method);
        scope.set_attribute("url.full", self.url);
        scope.set_attribute("url.path", self.path);
        scope.set_attribute("url.scheme", self.scheme);
        scope.set_attribute("http.request.headers", Value::Object(self.headers));
        if let Some(query) = self.query {
            scope.set_attribute("url.query", query);
        }
        if let Some(host) = self.host {
            scope.set_attribute("server.address", host);
        }
        if let Some(user_agent) = self.user_agent {
            scope.set_attribute("user_agent.original", user_agent);
        }
        if let Some(client_address) = self.client_address {
            scope.set_attribute("client.address", client_address);
        }
        if let Some(route) = self.route {
            scope.set_attribute("http.route", route);
        }
        if let Some(framework) = self.framework {
            scope.set_attribute("flare.framework.name", framework);
        }

        scope
    }

    /// Returns the root span of the request, a `request` span of kind `server`.
    ///
    /// The span is always a root (`parent: None`), so a span around the whole
    /// server doesn't swallow every request. It continues the trace of the
    /// `traceparent` header. Record the response with [`record_status`].
    ///
    /// Each header becomes an `http.request.header.<name>` attribute, the
    /// OpenTelemetry name, with sensitive values redacted.
    pub fn span(&self) -> Span {
        let span = tracing::info_span!(
            parent: None,
            "request",
            otel.name = %format_args!(
                "{} {}",
                self.method,
                self.route.as_ref().unwrap_or(&self.path)
            ),
            otel.kind = "server",
            otel.status_code = Empty,
            http.request.method = %self.method,
            http.route = self.route.as_deref(),
            http.response.status_code = Empty,
            flare.framework.name = self.framework,
            url.full = %self.url,
            url.path = %self.path,
            user_agent.original = self.user_agent.as_deref(),
            client.address = self.client_address.as_deref(),
        );

        if let Some(traceparent) = &self.traceparent {
            span.set_parent_from_traceparent(traceparent);
        }

        for (name, value) in &self.headers {
            if let Some(value) = value.as_str() {
                // OpenTelemetry sends a list of values. Repeated headers are
                // already joined into one value.
                let values = AnyValue::Array(ArrayValue {
                    values: vec![AnyValue::from(value)],
                });
                span.set_attribute(format!("http.request.header.{name}"), values);
            }
        }

        span
    }
}

/// Returns the IP address of a client for [`RequestDetails::client_address`].
///
/// Returns `None` when Flare isn't running, or when
/// [`Config::censor_client_ips`](flareapp_core::Config::censor_client_ips) is on.
/// An IPv4 address that the server got as an IPv6 address, like
/// `::ffff:192.0.2.1`, is sent as IPv4.
pub fn client_address(ip: IpAddr) -> Option<String> {
    let client = flareapp_core::current()?;
    (!client.censors_client_ips()).then(|| ip.to_canonical().to_string())
}

/// Records the response status on a request span. A 5xx status marks the span as
/// failed.
pub fn record_status(span: &Span, status: u16) {
    span.record("http.response.status_code", status);
    if status >= 500 {
        record_failure(span);
    }
}

/// Marks a request span as failed, for a request that ended with an error.
pub fn record_failure(span: &Span) {
    span.record("otel.status_code", "error");
}

/// Returns all headers as an object, with sensitive values replaced. A header that
/// appears more than once is joined with `, `.
///
/// The names must be lowercase, which is how the `http` crate stores them.
pub fn redact_headers<'a, I>(headers: I) -> Map<String, Value>
where
    I: IntoIterator<Item = (&'a str, &'a [u8])>,
{
    let mut redacted = Map::new();

    for (name, value) in headers {
        if REDACTED_HEADERS.contains(&name) {
            redacted.insert(name.to_owned(), Value::from("<CENSORED>"));
            continue;
        }

        let value = String::from_utf8_lossy(value);
        match redacted.get_mut(name) {
            Some(Value::String(joined)) => {
                joined.push_str(", ");
                joined.push_str(&value);
            }
            _ => {
                redacted.insert(name.to_owned(), Value::from(value.into_owned()));
            }
        }
    }

    redacted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_headers_are_redacted() {
        let headers = redact_headers([("authorization", b"Bearer secret".as_slice())]);

        assert_eq!(headers["authorization"], "<CENSORED>");
    }

    #[test]
    fn repeated_headers_are_joined() {
        let headers = redact_headers([
            ("accept", b"text/html".as_slice()),
            ("accept", b"application/json".as_slice()),
        ]);

        assert_eq!(headers["accept"], "text/html, application/json");
    }
}
