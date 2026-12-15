//! Builds the request data and the root span that the Flare web integrations
//! send for each request.
//!
//! `flareapp-tower` and `flareapp-actix` use this crate, so both send the same
//! attributes. Apps do not need this crate.
//!
//! This crate redacts sensitive headers: `Authorization`, `Proxy-Authorization`,
//! `Cookie`, `Set-Cookie`, `API-KEY`, `X-API-KEY`, `X-CSRF-TOKEN` and
//! `X-XSRF-TOKEN`. When
//! [`Config::censor_client_ips`](flareapp_core::Config::censor_client_ips) is on,
//! this crate also redacts the headers that hold the IP address of the client,
//! like `X-Forwarded-For`.
//!
//! This crate also redacts URLs as OpenTelemetry asks: the user name, the
//! password, and sensitive query parameter values. See [`redact_url`] and
//! [`Config::censor_query_parameters`](flareapp_core::Config::censor_query_parameters).

use std::collections::BTreeMap;
use std::future::Future;
use std::net::IpAddr;

use serde_json::Value;
use tracing::field::Empty;
use tracing::instrument::Instrumented;
use tracing::{Instrument, Span};

use flareapp_core::{Scope, WebRequest, WithScope, web_entry_point};
use flareapp_otlp::{AnyValue, ArrayValue};
use flareapp_tracing::SpanExt;

/// Headers whose values are always redacted. The list has the same defaults as
/// the Flare PHP client.
const REDACTED_HEADERS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "api-key",
    "x-api-key",
    "x-csrf-token",
    "x-xsrf-token",
];

/// Headers that proxies use to pass on the IP address of the client.
/// [`redact_headers`] redacts these headers when
/// [`Config::censor_client_ips`](flareapp_core::Config::censor_client_ips) is on.
const CLIENT_IP_HEADERS: &[&str] = &[
    "forwarded",
    "x-forwarded-for",
    "x-real-ip",
    "x-client-ip",
    "cf-connecting-ip",
    "true-client-ip",
    "fastly-client-ip",
];

/// Query parameters whose values are always redacted. The signed URL names
/// follow OpenTelemetry. Password fields follow the Flare PHP client. Tokens
/// and authorization codes are also redacted, so callback URLs do not leak them.
const REDACTED_QUERY_KEYS: &[&str] = &[
    "token",
    "password",
    "password_confirmation",
    "code",
    "X-Amz-Signature",
    "X-Amz-Credential",
    "X-Amz-Security-Token",
    "AWSAccessKeyId",
    "Signature",
    "sig",
    "X-Goog-Signature",
];

/// The value that replaces a redacted part of a URL, as OpenTelemetry asks.
const REDACTED: &str = "REDACTED";

/// The value that replaces a redacted header.
///
/// Headers follow the Flare PHP client. Its placeholder names the type of the
/// value that it replaces, and a header value is always a string. URLs follow
/// OpenTelemetry, which asks for [`REDACTED`] in `url.full`.
const CENSORED: &str = "<CENSORED:string>";

/// The parts of a request that the Flare client sends to Flare. A web integration
/// reads these parts from the request type of its framework.
///
/// # Examples
///
/// ```
/// use flareapp_web::RequestDetails;
///
/// let mut details = RequestDetails {
///     method: "GET".to_owned(),
///     url: "https://shop.test/users/7".to_owned(),
///     path: "/users/7".to_owned(),
///     scheme: "https".to_owned(),
///     ..RequestDetails::default()
/// };
/// details.read_headers([("user-agent", b"curl/8.0".as_slice())]);
/// assert_eq!(details.user_agent.as_deref(), Some("curl/8.0"));
///
/// let (span, scope) = details.into_span_and_scope();
/// ```
#[derive(Debug, Clone, Default)]
pub struct RequestDetails {
    /// The HTTP method, like `GET`.
    pub method: String,
    /// The whole URL, like `https://shop.test/users/7?tab=orders`. When the host
    /// is unknown, the URL has only the path and the query.
    ///
    /// Set the URL as the request has it. [`RequestDetails::into_span_and_scope`]
    /// redacts it.
    pub url: String,
    /// The path, like `/users/7`.
    pub path: String,
    /// The query string without the `?`, like `tab=orders`.
    pub query: Option<String>,
    /// The URL scheme, `http` or `https`.
    pub scheme: String,
    /// The host, from the URL or the `Host` header. The host has the port when the
    /// request names one, like `shop.test:8080` or `[::1]:8000`.
    ///
    /// The URL keeps the host as it is. The request data splits the host into
    /// `server.address` and `server.port`, as OpenTelemetry asks.
    pub host: Option<String>,
    /// The route pattern that matched, like `/users/{id}`.
    pub route: Option<String>,
    /// The `User-Agent` header. [`RequestDetails::read_headers`] sets it.
    pub user_agent: Option<String>,
    /// The IP address of the client. `None` when the address is unknown, or when
    /// the app does not send client IP addresses.
    pub client_address: Option<ClientAddress>,
    /// The `traceparent` header of a caller that continues its trace.
    /// [`RequestDetails::read_headers`] sets it.
    pub traceparent: Option<String>,
    /// All headers, with the sensitive values redacted.
    /// [`RequestDetails::read_headers`] sets them.
    pub headers: RedactedHeaders,
    /// The framework that handles the request, like `axum` or `actix`.
    pub framework: Option<&'static str>,
}

/// The headers of a request, with the sensitive values redacted.
///
/// Only [`redact_headers`] can put headers in this type. So the headers of a
/// [`RequestDetails`] are always redacted, and a web integration cannot send the
/// raw headers by mistake. A raw header map does not compile:
///
/// ```compile_fail
/// let details = flareapp_web::RequestDetails {
///     headers: serde_json::Map::new(),
///     ..Default::default()
/// };
/// ```
#[derive(Debug, Clone, Default)]
pub struct RedactedHeaders(BTreeMap<String, String>);

impl RedactedHeaders {
    /// Returns the headers as one JSON object, for `http.request.headers`.
    fn into_json(self) -> Value {
        let headers = self
            .0
            .into_iter()
            .map(|(name, value)| (name, Value::String(value)))
            .collect();

        Value::Object(headers)
    }
}

/// The IP address of a client, as the Flare client sends it in `client.address`.
///
/// Only [`client_address`] creates this type. That function returns `None` when
/// [`Config::censor_client_ips`](flareapp_core::Config::censor_client_ips) is on,
/// so a web integration cannot send the IP address of a client when the app
/// turned that setting on. A plain string does not compile:
///
/// ```compile_fail
/// let details = flareapp_web::RequestDetails {
///     client_address: Some("192.0.2.1".to_owned()),
///     ..Default::default()
/// };
/// ```
#[derive(Debug, Clone)]
pub struct ClientAddress(String);

impl RequestDetails {
    /// Sets `user_agent`, `traceparent` and `headers` from all headers of the
    /// request, in one pass over the headers. The headers get their sensitive
    /// values redacted, as [`redact_headers`] describes.
    ///
    /// The names must be lowercase, which is how the `http` crate stores them.
    /// When a header appears more than once, `user_agent` and `traceparent` get
    /// the first value. They stay `None` when that value has bytes that are not
    /// visible ASCII, the same rule as `HeaderValue::to_str` of the `http` crate.
    pub fn read_headers<'a, I>(&mut self, headers: I)
    where
        I: IntoIterator<Item = (&'a str, &'a [u8])>,
    {
        let mut user_agent = None;
        let mut traceparent = None;
        let headers = headers.into_iter().inspect(|&(name, value)| match name {
            "user-agent" if user_agent.is_none() => user_agent = Some(value),
            "traceparent" if traceparent.is_none() => traceparent = Some(value),
            _ => {}
        });

        self.headers = redact_headers(headers);
        self.user_agent = user_agent.and_then(header_text);
        self.traceparent = traceparent.and_then(header_text);
    }

    /// Sets `url`, `path`, `query`, `scheme` and `host` from the parts of the
    /// request that the web framework gives.
    ///
    /// `path_and_query` is the path with the query, like `/users/7?tab=orders`.
    /// `host` is `None` when the host is unknown. The URL then has only the path
    /// and the query. This function leaves out an empty query, like the query
    /// in `/users/7?`. Then `query` is `None`.
    ///
    /// An empty path becomes `/`, in the path and in the URL. A request like
    /// `GET http://shop.test?tab=1` has an empty path. The URL of that request
    /// is then `http://shop.test/?tab=1`.
    pub fn set_url(&mut self, scheme: String, host: Option<String>, path_and_query: &str) {
        let query_start = path_and_query.find('?').unwrap_or(path_and_query.len());
        let (path, after_path) = path_and_query.split_at(query_start);
        let query = after_path
            .strip_prefix('?')
            .filter(|query| !query.is_empty());
        let path = if path.is_empty() { "/" } else { path };

        self.url = match &host {
            Some(host) => format!("{scheme}://{host}{path}{after_path}"),
            None => format!("{path}{after_path}"),
        };
        path.clone_into(&mut self.path);
        self.query = query.map(str::to_owned);
        self.scheme = scheme;
        self.host = host;
    }

    /// Calls the handler of the request inside the request span and the request
    /// scope. The function returns the span and the future of the request.
    ///
    /// The function gives the request span to `call`, and `call` returns the
    /// future of the request. The synchronous code in `call`, like
    /// `Service::call` of the handler, runs with the request scope on the scope
    /// stack. A `configure_scope`, `glow` or log line in that code then changes
    /// the scope of the request, not the app-wide scope. The returned future runs
    /// inside the span and the scope at each poll.
    ///
    /// To report an error after the response, put that code in an `async` block
    /// that `call` returns. The code then runs inside the span and the scope. To
    /// record the response status, call [`record_status`] with the returned span.
    ///
    /// The span and the scope are the span and the scope that
    /// [`RequestDetails::into_span_and_scope`] returns.
    ///
    /// # Examples
    ///
    /// The closure gets the request span. The `async` block that the closure
    /// returns can then record the response status:
    ///
    /// ```
    /// use flareapp_web::RequestDetails;
    ///
    /// # async fn handle() -> u16 { 200 }
    /// # async fn example() {
    /// let mut details = RequestDetails {
    ///     method: "GET".to_owned(),
    ///     ..RequestDetails::default()
    /// };
    /// details.set_url("https".to_owned(), Some("shop.test".to_owned()), "/users/7");
    ///
    /// let (_, request) = details.run_request(|span| {
    ///     let span = span.clone();
    ///
    ///     async move {
    ///         let status = handle().await;
    ///         flareapp_web::record_status(&span, status);
    ///
    ///         status
    ///     }
    /// });
    /// request.await;
    /// # }
    /// ```
    ///
    /// A middleware can also use the returned span. The middleware then records
    /// the status after the future of the request is done:
    ///
    /// ```
    /// # async fn handle() -> u16 { 200 }
    /// # async fn example(details: flareapp_web::RequestDetails) {
    /// let (span, request) = details.run_request(|_| handle());
    /// let status = request.await;
    /// flareapp_web::record_status(&span, status);
    /// # }
    /// ```
    pub fn run_request<F, C>(self, call: C) -> (Span, WithScope<Instrumented<F>>)
    where
        F: Future,
        C: FnOnce(&Span) -> F,
    {
        let (span, scope) = self.into_span_and_scope();
        let future = WithScope::build(scope, || {
            span.in_scope(|| call(&span)).instrument(span.clone())
        });

        (span, future)
    }

    /// Returns the root span and the scope of the request. Both get the URL that
    /// [`redact_url`] returns, so neither has the user name, the password or the
    /// signature of the URL.
    ///
    /// Most integrations call [`RequestDetails::run_request`] instead. That
    /// function runs the handler inside the span and the scope. To do the same
    /// work yourself, call the handler inside the span. Then run the future of the
    /// request with the scope, through
    /// [`WithScope::build`](flareapp_core::WithScope::build). Record the response
    /// on the span with [`record_status`].
    ///
    /// The span is a `request` span of kind `server`. It is always a root
    /// (`parent: None`), so a span around the whole server does not become the
    /// parent of every request. It continues the trace of the `traceparent`
    /// header.
    ///
    /// The name of the span is the method and the route, like `GET /users/{id}`.
    /// Without a route, the name is only the method. A name with the path, like
    /// `GET /users/7`, gives each user a separate span name. An unknown
    /// method, like `PURGE`, becomes `HTTP` in the name and `_OTHER` in
    /// `http.request.method`, as OpenTelemetry asks. `http.request.method_original`
    /// then has the real method. See [`known_method`].
    ///
    /// Each header becomes an `http.request.header.<name>` attribute on the span,
    /// the OpenTelemetry name, with sensitive values redacted.
    ///
    /// The scope has the request data as attributes, and a `web` entry point with
    /// the URL. When both the route and the framework are known, the entry point
    /// gets the route as its handler, like `GET /users/{id}`, with the handler type
    /// `<framework>_route`, like `axum_route`. Otherwise Flare lists the request
    /// under its method and path, like `GET /users/7`, as Flare's protocol does for
    /// apps without a router.
    pub fn into_span_and_scope(self) -> (Span, Scope) {
        let url = redact_url(&self.url);
        let span = self.span(&url);
        let scope = self.into_scope(url);

        (span, scope)
    }

    /// Returns the request data that an error report gets, like `url.full` and
    /// `http.request.headers`. The URL is redacted, as [`redact_url`] describes.
    ///
    /// Use this function for a framework that makes the request span itself, like
    /// Laravel for Rust. [`RequestDetails::into_span_and_scope`] returns the same
    /// data in the scope of the request.
    pub fn into_attributes(self) -> Vec<(&'static str, Value)> {
        let url = redact_url(&self.url);

        self.attributes_with_url(url)
    }

    /// Returns the scope of the request. `url` is the redacted URL.
    fn into_scope(self, url: String) -> Scope {
        let entry_point = web_entry_point(&WebRequest {
            url: &url,
            method: Some(&self.method),
            route: self.route.as_deref(),
            path: Some(&self.path),
            framework: self.framework,
        });

        let mut scope = Scope::default();
        scope.set_entry_point(entry_point);
        for (key, value) in self.attributes_with_url(url) {
            scope.set_attribute(key, value);
        }

        scope
    }

    /// Returns the request data for an error report. `url` is the redacted URL.
    ///
    /// `server.address` is the host without the port, and `server.port` is the
    /// port as a number. A host without a port gives no `server.port`. A host
    /// without an address, like `:8080`, gives neither.
    fn attributes_with_url(self, url: String) -> Vec<(&'static str, Value)> {
        let (address, port) = match self.host.as_deref().map(split_host_port) {
            Some((address, port)) if !address.is_empty() => (Some(address.to_owned()), port),
            _ => (None, None),
        };
        let mut attributes = vec![
            ("http.request.method", Value::String(self.method)),
            ("url.full", Value::String(url)),
            ("url.path", Value::String(self.path)),
            ("url.scheme", Value::String(self.scheme)),
            ("http.request.headers", self.headers.into_json()),
        ];
        if let Some(port) = port {
            attributes.push(("server.port", Value::from(port)));
        }
        let optional = [
            ("url.query", self.query.map(|query| redact_query(&query))),
            ("server.address", address),
            ("user_agent.original", self.user_agent),
            (
                "client.address",
                self.client_address.map(|ClientAddress(address)| address),
            ),
            ("http.route", self.route),
            ("flare.framework.name", self.framework.map(str::to_owned)),
        ];
        attributes.extend(
            optional
                .into_iter()
                .filter_map(|(key, value)| Some((key, Value::String(value?)))),
        );

        attributes
    }

    /// Returns the root span of the request. `url` is the redacted URL.
    fn span(&self, url: &str) -> Span {
        let method = known_method(&self.method);
        let name_method = if method == OTHER { "HTTP" } else { method };
        let span = tracing::info_span!(
            parent: None,
            "request",
            otel.name = %match &self.route {
                Some(route) => format!("{name_method} {route}"),
                None => name_method.to_owned(),
            },
            otel.kind = "server",
            otel.status_code = Empty,
            http.request.method = method,
            http.request.method_original = (method != self.method).then_some(self.method.as_str()),
            http.route = self.route.as_deref(),
            http.response.status_code = Empty,
            flare.framework.name = self.framework,
            url.full = url,
            url.path = %self.path,
            user_agent.original = self.user_agent.as_deref(),
            client.address = self.client_address.as_ref().map(|address| address.0.as_str()),
        );

        if let Some(traceparent) = &self.traceparent {
            span.set_parent_from_traceparent(traceparent);
        }

        if span.is_recorded() {
            for (name, value) in &self.headers.0 {
                // OpenTelemetry stores each header as a list of values.
                // `redact_headers` already joined repeated headers, so the list
                // has one value.
                let values = AnyValue::Array(ArrayValue {
                    values: vec![AnyValue::from(value.as_str())],
                });
                span.set_attribute(format!("http.request.header.{name}"), values);
            }
        }

        span
    }
}

/// The value that OpenTelemetry uses for an HTTP method or an error type that the
/// instrumentation does not know.
pub const OTHER: &str = "_OTHER";

/// Returns the method as OpenTelemetry names it: one of the methods of RFC 9110,
/// `PATCH` from RFC 5789, `QUERY`, or [`OTHER`]. Each custom method becomes
/// [`OTHER`], so that custom methods do not make many span names.
pub fn known_method(method: &str) -> &str {
    match method {
        "GET" | "HEAD" | "POST" | "PUT" | "DELETE" | "CONNECT" | "OPTIONS" | "TRACE" | "PATCH"
        | "QUERY" => method,
        _ => OTHER,
    }
}

/// Returns the IP address of a client for [`RequestDetails::client_address`].
///
/// Returns `None` when the Flare client is not running, or when
/// [`Config::censor_client_ips`](flareapp_core::Config::censor_client_ips) is on.
/// An IPv4 address in IPv6 form, like `::ffff:192.0.2.1`, becomes the plain IPv4
/// address `192.0.2.1`.
pub fn client_address(ip: IpAddr) -> Option<ClientAddress> {
    let client = flareapp_core::current()?;
    if client.censors_client_ips() {
        return None;
    }

    Some(ClientAddress(ip.to_canonical().to_string()))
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

/// Returns all headers, with the sensitive values redacted. The value of a
/// sensitive header becomes `<CENSORED:string>`. The crate docs list the sensitive
/// headers. A header that appears more than once is joined with `, `.
///
/// The names must be lowercase, which is how the `http` crate stores them.
///
/// # Examples
///
/// ```
/// let headers = flareapp_web::redact_headers([
///     ("authorization", b"Bearer secret".as_slice()),
///     ("accept", b"text/html".as_slice()),
///     ("accept", b"application/json".as_slice()),
/// ]);
///
/// let headers = format!("{headers:?}");
/// assert!(headers.contains(r#""authorization": "<CENSORED:string>""#));
/// assert!(headers.contains(r#""accept": "text/html, application/json""#));
/// ```
pub fn redact_headers<'a, I>(headers: I) -> RedactedHeaders
where
    I: IntoIterator<Item = (&'a str, &'a [u8])>,
{
    let censors_client_ips =
        flareapp_core::current().is_some_and(|client| client.censors_client_ips());
    let mut redacted = BTreeMap::new();

    for (name, value) in headers {
        if REDACTED_HEADERS.contains(&name)
            || (censors_client_ips && CLIENT_IP_HEADERS.contains(&name))
        {
            redacted.insert(name.to_owned(), CENSORED.to_owned());
            continue;
        }

        let value = String::from_utf8_lossy(value);
        match redacted.get_mut(name) {
            Some(joined) => {
                joined.push_str(", ");
                joined.push_str(&value);
            }
            None => {
                redacted.insert(name.to_owned(), value.into_owned());
            }
        }
    }

    RedactedHeaders(redacted)
}

/// Returns a header value as text when every byte is visible ASCII or a tab, the
/// same rule as `HeaderValue::to_str` of the `http` crate.
fn header_text(value: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(value).ok()?;
    let is_visible = text
        .chars()
        .all(|character| character == '\t' || (' '..='~').contains(&character));

    is_visible.then(|| text.to_owned())
}

/// Splits a host, like `shop.test:8080`, into the address and the port, for
/// `server.address` and `server.port`.
///
/// The address of an IPv6 host has no square brackets: `[::1]:8000` becomes `::1`
/// and `8000`. The port is `None` when the host has no port, or when the port is
/// not a number from 1 to 65535 in digits only. The user info before an `@`, like
/// in a forwarded `user:secret@shop.test`, is not part of the address. A host
/// that this function cannot read stays the address, without a port.
fn split_host_port(host: &str) -> (&str, Option<u16>) {
    let host = host.rsplit('@').next().unwrap_or(host);
    let (address, port) = match host.strip_prefix('[') {
        Some(rest) => match rest.split_once(']') {
            Some((address, after)) => (address, after.strip_prefix(':')),
            None => return (host, None),
        },
        None => match host.split_once(':') {
            // Two colons or more is an IPv6 address without square brackets.
            Some((_, port)) if port.contains(':') => return (host, None),
            Some((address, port)) => (address, Some(port)),
            None => (host, None),
        },
    };
    let port = port
        .filter(|port| port.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|port| port.parse::<u16>().ok())
        .filter(|&port| port != 0);

    (address, port)
}

/// Returns `url` with the user name, the password and sensitive query parameter
/// values replaced by `REDACTED`, as OpenTelemetry asks for `url.full`.
/// See [`redact_query`] for the parameter names and matching rules.
///
/// # Examples
///
/// ```
/// let url = flareapp_web::redact_url("https://me:secret@shop.test/a?X-Amz-Signature=abc&page=2");
///
/// assert_eq!(url, "https://REDACTED:REDACTED@shop.test/a?X-Amz-Signature=REDACTED&page=2");
/// ```
pub fn redact_url(url: &str) -> String {
    let (url, fragment) = match url.split_once('#') {
        Some((url, fragment)) => (url, Some(fragment)),
        None => (url, None),
    };
    let (start, query) = match url.split_once('?') {
        Some((start, query)) => (start, Some(query)),
        None => (url, None),
    };

    let mut redacted = redact_user_info(start);
    if let Some(query) = query {
        redacted.push('?');
        redacted.push_str(&redact_query(query));
    }
    if let Some(fragment) = fragment {
        redacted.push('#');
        redacted.push_str(fragment);
    }

    redacted
}

/// Returns `start` with the user name and password replaced by `REDACTED`.
/// `start` is the part of a URL before the `?`.
fn redact_user_info(start: &str) -> String {
    let Some((scheme, rest)) = start.split_once("://") else {
        return start.to_owned();
    };
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let (authority, path) = rest.split_at(authority_end);
    let Some((user_info, host)) = authority.rsplit_once('@') else {
        return start.to_owned();
    };

    let user_info = if user_info.contains(':') {
        "REDACTED:REDACTED"
    } else {
        REDACTED
    };

    format!("{scheme}://{user_info}@{host}{path}")
}

/// Returns `query`, a query string without the `?`, with sensitive values
/// replaced by `REDACTED`.
///
/// The default parameter names are `token`, `password`, `password_confirmation`,
/// `code`, `signature`, `sig`, `X-Amz-Signature`, `X-Amz-Credential`,
/// `X-Amz-Security-Token`, `AWSAccessKeyId` and `X-Goog-Signature`. The active
/// client's [`Config::censor_query_parameters`](flareapp_core::Config::censor_query_parameters)
/// adds names to these defaults. Defaults also apply without an active client.
///
/// Names match exactly after URL decoding, ignoring ASCII letter case. Each
/// occurrence is redacted, including empty values. Unmatched parameters and
/// their encoding stay unchanged. Nested names like `user[token]` need an exact
/// configured name. This function does not scrub secrets in paths or fragments.
///
/// # Examples
///
/// ```
/// assert_eq!(flareapp_web::redact_query("sig=abc&page=2"), "sig=REDACTED&page=2");
/// assert_eq!(flareapp_web::redact_query("SIG=abc&page=2"), "SIG=REDACTED&page=2");
/// ```
pub fn redact_query(query: &str) -> String {
    let client = flareapp_core::current();
    let additional = client
        .as_ref()
        .map_or(&[][..], |client| client.censored_query_parameters());
    if !query
        .split('&')
        .any(|parameter| redacted_key(parameter, additional).is_some())
    {
        return query.to_owned();
    }

    query
        .split('&')
        .map(|parameter| match redacted_key(parameter, additional) {
            Some(key) => format!("{key}={REDACTED}"),
            None => parameter.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

/// Returns the name of a URL parameter, like `sig` in `sig=abc`, when the value
/// of the parameter must be redacted.
fn redacted_key<'a>(parameter: &'a str, additional: &[String]) -> Option<&'a str> {
    let (key, _) = parameter.split_once('=')?;
    let (decoded, _) = form_urlencoded::parse(key.as_bytes()).next()?;

    REDACTED_QUERY_KEYS
        .iter()
        .copied()
        .chain(additional.iter().map(String::as_str))
        .any(|redacted| redacted.eq_ignore_ascii_case(&decoded))
        .then_some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_methods_keep_their_name() {
        assert_eq!(known_method("QUERY"), "QUERY");
    }

    #[test]
    fn unknown_methods_become_other() {
        assert_eq!(known_method("PURGE"), OTHER);
    }

    #[test]
    fn methods_are_case_sensitive() {
        assert_eq!(known_method("get"), OTHER);
    }

    #[test]
    fn sensitive_headers_are_redacted() {
        let headers = redact_headers([("authorization", b"Bearer secret".as_slice())]);

        assert_eq!(headers.0["authorization"], "<CENSORED:string>");
    }

    #[test]
    fn every_sensitive_header_is_redacted() {
        for name in REDACTED_HEADERS {
            let headers = redact_headers([(*name, b"secret".as_slice())]);

            assert_eq!(headers.0[*name], "<CENSORED:string>", "{name}");
        }
    }

    #[test]
    fn repeated_headers_are_joined() {
        let headers = redact_headers([
            ("accept", b"text/html".as_slice()),
            ("accept", b"application/json".as_slice()),
        ]);

        assert_eq!(headers.0["accept"], "text/html, application/json");
    }

    #[test]
    fn set_url_builds_the_url_path_and_query() {
        let mut details = RequestDetails::default();

        details.set_url(
            "https".to_owned(),
            Some("shop.test".to_owned()),
            "/users/7?tab=orders",
        );

        assert_eq!(details.url, "https://shop.test/users/7?tab=orders");
        assert_eq!(details.path, "/users/7");
        assert_eq!(details.query.as_deref(), Some("tab=orders"));
        assert_eq!(details.scheme, "https");
        assert_eq!(details.host.as_deref(), Some("shop.test"));
    }

    #[test]
    fn set_url_leaves_out_an_empty_query() {
        let mut details = RequestDetails::default();

        details.set_url("http".to_owned(), None, "/users/7?");

        assert_eq!(details.path, "/users/7");
        assert_eq!(details.query, None);
    }

    #[test]
    fn set_url_turns_an_empty_path_into_a_slash() {
        let mut details = RequestDetails::default();

        details.set_url("http".to_owned(), Some("shop.test".to_owned()), "?tab=1");

        assert_eq!(details.url, "http://shop.test/?tab=1");
        assert_eq!(details.path, "/");
        assert_eq!(details.query.as_deref(), Some("tab=1"));
    }

    #[test]
    fn set_url_without_a_host_has_only_the_path_and_query() {
        let mut details = RequestDetails::default();

        details.set_url("http".to_owned(), None, "/users/7?tab=orders");

        assert_eq!(details.url, "/users/7?tab=orders");
        assert_eq!(details.host, None);
    }

    #[test]
    fn read_headers_sets_the_user_agent() {
        let mut details = RequestDetails::default();

        details.read_headers([("user-agent", b"curl/8.0".as_slice())]);

        assert_eq!(details.user_agent.as_deref(), Some("curl/8.0"));
    }

    #[test]
    fn read_headers_sets_the_first_traceparent() {
        let mut details = RequestDetails::default();

        details.read_headers([
            ("traceparent", b"first".as_slice()),
            ("traceparent", b"second".as_slice()),
        ]);

        assert_eq!(details.traceparent.as_deref(), Some("first"));
    }

    #[test]
    fn read_headers_skips_a_user_agent_that_is_not_visible_ascii() {
        let mut details = RequestDetails::default();

        details.read_headers([("user-agent", "café/1.0".as_bytes())]);

        assert_eq!(details.user_agent, None);
    }

    #[test]
    fn read_headers_redacts_the_headers() {
        let mut details = RequestDetails::default();

        details.read_headers([("authorization", b"Bearer secret".as_slice())]);

        assert_eq!(details.headers.0["authorization"], "<CENSORED:string>");
    }

    #[test]
    fn client_ip_headers_are_kept_without_censoring() {
        let headers = redact_headers([("x-forwarded-for", b"203.0.113.7".as_slice())]);

        assert_eq!(headers.0["x-forwarded-for"], "203.0.113.7");
    }

    #[test]
    fn signed_url_parameters_are_redacted() {
        assert_eq!(
            redact_url("https://s3.test/a.zip?X-Amz-Signature=abc&page=2&sig=def"),
            "https://s3.test/a.zip?X-Amz-Signature=REDACTED&page=2&sig=REDACTED"
        );
    }

    #[test]
    fn parameter_names_ignore_letter_case() {
        assert_eq!(
            redact_query("signature=abc&SIG=def&Sig=ghi&X-AMZ-signature=jkl"),
            "signature=REDACTED&SIG=REDACTED&Sig=REDACTED&X-AMZ-signature=REDACTED"
        );
    }

    #[test]
    fn sensitive_query_parameters_are_redacted_by_default() {
        assert_eq!(
            redact_query(
                "token=first&password=secret&password_confirmation=secret&code=123&token=&TOKEN=last&signature=signed"
            ),
            "token=REDACTED&password=REDACTED&password_confirmation=REDACTED&code=REDACTED&token=REDACTED&TOKEN=REDACTED&signature=REDACTED"
        );
    }

    #[test]
    fn encoded_names_are_matched_without_reencoding_other_parameters() {
        assert_eq!(
            redact_url(
                "/callback?%74oken=secret&pass%77ord=secret&%63ode=secret&X-Amz-%53ignature=signed&q=a%20b+c&token_type=bearer&flag&&empty=#top"
            ),
            "/callback?%74oken=REDACTED&pass%77ord=REDACTED&%63ode=REDACTED&X-Amz-%53ignature=REDACTED&q=a%20b+c&token_type=bearer&flag&&empty=#top"
        );
    }

    #[test]
    fn laravel_signed_urls_keep_expires_and_redact_signature() {
        assert_eq!(
            redact_url("https://shop.test/unsubscribe/7?expires=1767225600&signature=9f8e"),
            "https://shop.test/unsubscribe/7?expires=1767225600&signature=REDACTED"
        );
        assert_eq!(
            redact_query("expires=1767225600&SIGNATURE=9f8e"),
            "expires=1767225600&SIGNATURE=REDACTED"
        );
    }

    #[test]
    fn user_names_and_passwords_are_redacted() {
        assert_eq!(
            redact_url("https://me:secret@shop.test/orders"),
            "https://REDACTED:REDACTED@shop.test/orders"
        );
    }

    #[test]
    fn user_names_without_a_password_are_redacted() {
        assert_eq!(
            redact_url("https://token@shop.test"),
            "https://REDACTED@shop.test"
        );
    }

    #[test]
    fn an_at_sign_in_the_path_is_not_a_user() {
        assert_eq!(
            redact_url("https://shop.test/users/@me?page=2#top"),
            "https://shop.test/users/@me?page=2#top"
        );
    }

    #[test]
    fn urls_without_secrets_stay_the_same() {
        assert_eq!(redact_url("/orders?page=2"), "/orders?page=2");
    }

    #[test]
    fn a_host_with_a_port_is_split() {
        assert_eq!(split_host_port("shop.test:8080"), ("shop.test", Some(8080)));
    }

    #[test]
    fn a_host_without_a_port_has_no_port() {
        assert_eq!(split_host_port("shop.test"), ("shop.test", None));
    }

    #[test]
    fn an_ipv6_host_loses_its_square_brackets() {
        assert_eq!(split_host_port("[::1]:8000"), ("::1", Some(8000)));
        assert_eq!(split_host_port("[::1]"), ("::1", None));
    }

    #[test]
    fn an_ipv6_address_without_square_brackets_has_no_port() {
        assert_eq!(split_host_port("::1"), ("::1", None));
    }

    #[test]
    fn a_port_that_is_not_a_port_number_is_left_out() {
        assert_eq!(split_host_port("shop.test:http"), ("shop.test", None));
        assert_eq!(split_host_port("shop.test:0"), ("shop.test", None));
        assert_eq!(split_host_port("shop.test:"), ("shop.test", None));
        assert_eq!(split_host_port("shop.test:+80"), ("shop.test", None));
    }

    #[test]
    fn the_user_info_of_a_forwarded_host_is_not_part_of_the_address() {
        assert_eq!(
            split_host_port("user:secret@shop.test:8080"),
            ("shop.test", Some(8080))
        );
    }

    #[test]
    fn a_host_without_an_address_gives_no_address_and_no_port() {
        let attributes = attributes_of_host(":8080");

        assert_eq!(attribute(&attributes, "server.address"), None);
        assert_eq!(attribute(&attributes, "server.port"), None);
    }

    /// Returns the request data of a request to `host`.
    fn attributes_of_host(host: &str) -> Vec<(&'static str, Value)> {
        let mut details = RequestDetails::default();
        details.set_url("http".to_owned(), Some(host.to_owned()), "/users/7");

        details.into_attributes()
    }

    fn attribute<'a>(attributes: &'a [(&'static str, Value)], key: &str) -> Option<&'a Value> {
        attributes
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value)
    }

    #[test]
    fn the_request_data_has_the_address_and_the_port_of_the_server() {
        let attributes = attributes_of_host("localhost:8000");

        assert_eq!(
            attribute(&attributes, "server.address"),
            Some(&Value::from("localhost"))
        );
        assert_eq!(
            attribute(&attributes, "server.port"),
            Some(&Value::from(8000))
        );
    }

    #[test]
    fn the_request_data_keeps_the_port_in_the_url() {
        let attributes = attributes_of_host("localhost:8000");

        assert_eq!(
            attribute(&attributes, "url.full"),
            Some(&Value::from("http://localhost:8000/users/7"))
        );
    }

    #[test]
    fn the_request_data_of_a_host_without_a_port_has_no_port() {
        let attributes = attributes_of_host("shop.test");

        assert_eq!(
            attribute(&attributes, "server.address"),
            Some(&Value::from("shop.test"))
        );
        assert_eq!(attribute(&attributes, "server.port"), None);
    }

    #[test]
    fn the_request_data_of_an_ipv6_host_has_the_address_without_square_brackets() {
        let attributes = attributes_of_host("[::1]:8000");

        assert_eq!(
            attribute(&attributes, "server.address"),
            Some(&Value::from("::1"))
        );
        assert_eq!(
            attribute(&attributes, "url.full"),
            Some(&Value::from("http://[::1]:8000/users/7"))
        );
    }

    /// The span and the scope of a request, as the web integrations send them.
    mod into_span_and_scope {
        use serde_json::{Value, json};
        use tracing::Instrument;

        use flareapp_core::test_support::{
            self, FakeTransport, TRACEPARENT, block_on, json_attribute, string_value,
        };
        use flareapp_core::{Config, ScopeFutureExt};

        use super::*;

        /// Returns the details of `GET /users/7?sig=secret&tab=orders` on
        /// `shop.test`, an axum request with the route `/users/{id}`. Call this
        /// function while the Flare client runs, because [`client_address`] reads
        /// the config.
        fn details() -> RequestDetails {
            let mut details = RequestDetails {
                method: "GET".to_owned(),
                url: "http://shop.test/users/7?sig=secret&tab=orders".to_owned(),
                path: "/users/7".to_owned(),
                query: Some("sig=secret&tab=orders".to_owned()),
                scheme: "http".to_owned(),
                host: Some("shop.test".to_owned()),
                route: Some("/users/{id}".to_owned()),
                client_address: client_address(IpAddr::from([192, 0, 2, 1])),
                framework: Some("axum"),
                ..RequestDetails::default()
            };
            details.read_headers([
                ("user-agent", b"curl/8.0".as_slice()),
                ("authorization", b"Bearer secret".as_slice()),
                ("x-forwarded-for", b"192.0.2.1".as_slice()),
                ("traceparent", TRACEPARENT.as_bytes()),
            ]);

            details
        }

        /// Handles a request the way the web integrations do. The handler runs in
        /// the span and the scope of the request, and reports an error. The response
        /// has the status `status`. Returns what the Flare client sent.
        fn handle<D: FnOnce() -> RequestDetails>(details: D, status: u16) -> FakeTransport {
            handle_configured(|config| config, details, status)
        }

        /// Like [`handle`], with more settings from `configure`.
        fn handle_configured<C, D>(configure: C, details: D, status: u16) -> FakeTransport
        where
            C: FnOnce(Config) -> Config,
            D: FnOnce() -> RequestDetails,
        {
            test_support::run_traced(flareapp_tracing::layer(), configure, || {
                let (span, scope) = details().into_span_and_scope();
                let handler = async { test_support::report_error() };
                block_on(handler.instrument(span.clone()).with_flare_scope(scope));
                record_status(&span, status);
            })
        }

        fn request_span(transport: &FakeTransport) -> Value {
            transport.spans().remove(0)
        }

        fn report_attributes(transport: &FakeTransport) -> Value {
            transport.bodies("/v1/errors")[0]["attributes"].clone()
        }

        #[test]
        fn the_span_is_named_after_the_method_and_the_route() {
            let span = request_span(&handle(details, 200));

            assert_eq!(span["name"], "GET /users/{id}");
        }

        #[test]
        fn the_span_of_a_request_without_a_route_is_named_after_the_method() {
            let span = request_span(&handle(
                || RequestDetails {
                    route: None,
                    ..details()
                },
                200,
            ));

            assert_eq!(span["name"], "GET");
        }

        #[test]
        fn the_span_is_a_server_span() {
            assert_eq!(request_span(&handle(details, 200))["kind"], 2);
        }

        #[test]
        fn the_span_is_a_request_span() {
            let span = request_span(&handle(details, 200));

            assert_eq!(
                json_attribute(&span, "flare.span_type"),
                Some(&string_value("request"))
            );
        }

        #[test]
        fn the_span_gets_the_route() {
            let span = request_span(&handle(details, 200));

            assert_eq!(
                json_attribute(&span, "http.route"),
                Some(&string_value("/users/{id}"))
            );
        }

        /// Returns the span of a `PURGE` request, a method that OpenTelemetry does
        /// not know.
        fn unknown_method_span() -> Value {
            request_span(&handle(
                || RequestDetails {
                    method: "PURGE".to_owned(),
                    ..details()
                },
                200,
            ))
        }

        #[test]
        fn the_span_of_an_unknown_method_is_named_http() {
            assert_eq!(unknown_method_span()["name"], "HTTP /users/{id}");
        }

        #[test]
        fn the_span_of_an_unknown_method_has_the_method_other() {
            assert_eq!(
                json_attribute(&unknown_method_span(), "http.request.method"),
                Some(&string_value("_OTHER"))
            );
        }

        #[test]
        fn the_span_of_an_unknown_method_keeps_the_original_method() {
            assert_eq!(
                json_attribute(&unknown_method_span(), "http.request.method_original"),
                Some(&string_value("PURGE"))
            );
        }

        #[test]
        fn the_span_continues_the_trace_of_the_traceparent_header() {
            let span = request_span(&handle(details, 200));

            assert_eq!(span["traceId"], "5b8efaf69a4d3c2b1e0f6a7b8c9daebf");
        }

        #[test]
        fn the_span_of_the_caller_is_the_parent() {
            let span = request_span(&handle(details, 200));

            assert_eq!(span["parentSpanId"], "051a2b3c4d5e6f70");
        }

        #[test]
        fn the_span_gets_the_request_headers() {
            let span = request_span(&handle(details, 200));

            assert_eq!(
                json_attribute(&span, "http.request.header.user-agent"),
                Some(&json!({ "arrayValue": { "values": [string_value("curl/8.0")] } }))
            );
        }

        #[test]
        fn the_span_gets_sensitive_headers_redacted() {
            let span = request_span(&handle(details, 200));

            assert_eq!(
                json_attribute(&span, "http.request.header.authorization"),
                Some(&json!({ "arrayValue": { "values": [string_value("<CENSORED:string>")] } }))
            );
        }

        #[test]
        fn the_span_gets_the_user_agent() {
            let span = request_span(&handle(details, 200));

            assert_eq!(
                json_attribute(&span, "user_agent.original"),
                Some(&string_value("curl/8.0"))
            );
        }

        #[test]
        fn the_span_gets_the_client_address() {
            let span = request_span(&handle(details, 200));

            assert_eq!(
                json_attribute(&span, "client.address"),
                Some(&string_value("192.0.2.1"))
            );
        }

        #[test]
        fn the_span_gets_the_redacted_url() {
            let span = request_span(&handle(details, 200));

            assert_eq!(
                json_attribute(&span, "url.full"),
                Some(&string_value(
                    "http://shop.test/users/7?sig=REDACTED&tab=orders"
                ))
            );
        }

        #[test]
        fn the_span_gets_the_redacted_url_as_web_entry_point() {
            let span = request_span(&handle(details, 200));

            assert_eq!(
                (
                    json_attribute(&span, "flare.entry_point.type"),
                    json_attribute(&span, "flare.entry_point.value"),
                ),
                (
                    Some(&string_value("web")),
                    Some(&string_value(
                        "http://shop.test/users/7?sig=REDACTED&tab=orders"
                    )),
                )
            );
        }

        #[test]
        fn the_span_of_a_request_without_a_route_is_listed_under_the_method_and_path() {
            let span = request_span(&handle(
                || RequestDetails {
                    route: None,
                    ..details()
                },
                200,
            ));

            assert_eq!(
                json_attribute(&span, "flare.entry_point.handler.identifier"),
                Some(&string_value("GET /users/7"))
            );
        }

        #[test]
        fn the_span_gets_the_response_status() {
            let span = request_span(&handle(details, 404));

            assert_eq!(
                json_attribute(&span, "http.response.status_code"),
                Some(&json!({ "intValue": 404 }))
            );
        }

        #[test]
        fn client_errors_leave_the_span_status_unset() {
            assert_eq!(request_span(&handle(details, 404))["status"]["code"], 0);
        }

        #[test]
        fn server_errors_mark_the_span_as_failed() {
            assert_eq!(request_span(&handle(details, 500))["status"]["code"], 2);
        }

        #[test]
        fn the_scope_gets_the_redacted_url() {
            let attributes = report_attributes(&handle(details, 200));

            assert_eq!(
                attributes["url.full"],
                "http://shop.test/users/7?sig=REDACTED&tab=orders"
            );
        }

        #[test]
        fn the_scope_gets_the_port_of_the_server_as_a_number() {
            let attributes = report_attributes(&handle(
                || RequestDetails {
                    url: "http://shop.test:8080/users/7".to_owned(),
                    host: Some("shop.test:8080".to_owned()),
                    ..details()
                },
                200,
            ));

            assert_eq!(
                (
                    &attributes["server.address"],
                    &attributes["server.port"],
                    &attributes["url.full"]
                ),
                (
                    &json!("shop.test"),
                    &json!(8080),
                    &json!("http://shop.test:8080/users/7")
                )
            );
        }

        #[test]
        fn the_scope_gets_the_redacted_query() {
            let attributes = report_attributes(&handle(details, 200));

            assert_eq!(attributes["url.query"], "sig=REDACTED&tab=orders");
        }

        #[test]
        fn configured_query_parameters_are_redacted_in_reports_spans_and_entry_points() {
            let transport = handle_configured(
                |config| {
                    config
                        .censor_query_parameters(["api_key", "user[token]"])
                        .censor_query_parameters(["access token"])
                },
                || {
                    let mut request = details();
                    request.set_url(
                        "http".to_owned(),
                        Some("shop.test".to_owned()),
                        "/users/7?API_KEY=one&api_key=two&user%5Btoken%5D=three&access+token=four&token=five&tab=a%20b",
                    );

                    request
                },
                200,
            );
            let expected_query = "API_KEY=REDACTED&api_key=REDACTED&user%5Btoken%5D=REDACTED&access+token=REDACTED&token=REDACTED&tab=a%20b";
            let expected_url = format!("http://shop.test/users/7?{expected_query}");
            let attributes = report_attributes(&transport);
            let span = request_span(&transport);

            assert_eq!(attributes["url.query"], expected_query);
            assert_eq!(attributes["url.full"], expected_url);
            assert_eq!(attributes["flare.entry_point.value"], expected_url);
            assert_eq!(
                json_attribute(&span, "url.full"),
                Some(&string_value(&expected_url))
            );
            assert_eq!(
                json_attribute(&span, "flare.entry_point.value"),
                Some(&string_value(&expected_url))
            );
        }

        #[test]
        fn the_scope_gets_sensitive_headers_redacted() {
            let attributes = report_attributes(&handle(details, 200));

            assert_eq!(
                attributes["http.request.headers"]["authorization"],
                "<CENSORED:string>"
            );
        }

        #[test]
        fn the_scope_gets_the_redacted_url_as_web_entry_point() {
            let attributes = report_attributes(&handle(details, 200));

            assert_eq!(
                (
                    &attributes["flare.entry_point.type"],
                    &attributes["flare.entry_point.value"]
                ),
                (
                    &json!("web"),
                    &json!("http://shop.test/users/7?sig=REDACTED&tab=orders")
                )
            );
        }

        #[test]
        fn the_scope_gets_the_route_of_the_framework_as_entry_point_handler() {
            let attributes = report_attributes(&handle(details, 200));

            assert_eq!(
                (
                    &attributes["flare.entry_point.handler.identifier"],
                    &attributes["flare.entry_point.handler.type"]
                ),
                (&json!("GET /users/{id}"), &json!("axum_route"))
            );
        }

        #[test]
        fn the_scope_of_a_request_without_a_route_is_listed_under_the_method_and_path() {
            let attributes = report_attributes(&handle(
                || RequestDetails {
                    route: None,
                    ..details()
                },
                200,
            ));

            assert_eq!(
                attributes["flare.entry_point.handler.identifier"],
                "GET /users/7"
            );
        }

        /// Handles a request while the config censors the IP addresses of clients.
        fn censored_request() -> FakeTransport {
            handle_configured(|config| config.censor_client_ips(true), details, 200)
        }

        #[test]
        fn censored_client_addresses_are_left_out_of_the_scope() {
            let attributes = report_attributes(&censored_request());

            assert_eq!(attributes.get("client.address"), None);
        }

        #[test]
        fn censored_client_addresses_are_left_out_of_the_span() {
            let span = request_span(&censored_request());

            assert_eq!(json_attribute(&span, "client.address"), None);
        }

        #[test]
        fn censoring_redacts_the_client_ip_headers_of_the_scope() {
            let attributes = report_attributes(&censored_request());

            assert_eq!(
                attributes["http.request.headers"]["x-forwarded-for"],
                "<CENSORED:string>"
            );
        }

        #[test]
        fn censoring_redacts_the_client_ip_headers_of_the_span() {
            let span = request_span(&censored_request());

            assert_eq!(
                json_attribute(&span, "http.request.header.x-forwarded-for"),
                Some(&json!({ "arrayValue": { "values": [string_value("<CENSORED:string>")] } }))
            );
        }
    }
}
