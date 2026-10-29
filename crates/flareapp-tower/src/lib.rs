//! Tower middleware for Flare. Works with axum and every other server built on
//! tower.
//!
//! ```no_run
//! # use axum::{Router, routing::get};
//! let app: Router = Router::new()
//!     .route("/users/{id}", get(|| async { "ok" }))
//!     .layer(flareapp_tower::layer());
//! ```
//!
//! For each request, the middleware:
//!
//! - **Gives the request its own scope**, so error reports get the request data, and
//!   the user, context and breadcrumbs of one request don't mix with others.
//! - **Sets the entry point**: `web`, with the URL, and with the route like
//!   `GET /users/{id}` when the `axum` feature can read it.
//! - **Detects the framework**: when the wrapped service is an axum type, requests
//!   get `flare.framework.name: axum`. No feature is needed for that.
//! - **Starts a `rust_request` root span** when tracing is on. It continues the
//!   trace of an incoming `traceparent` header, records the response status, and
//!   marks the span as failed on a 5xx response or an error.
//!
//! Sensitive headers are redacted: `Authorization`, `Cookie`, `Set-Cookie`,
//! `API-KEY`, `X-CSRF-TOKEN` and `X-XSRF-TOKEN`.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use http::{HeaderMap, Request, Response};
use pin_project_lite::pin_project;
use serde_json::{Map, Value};
use tower_layer::Layer;
use tower_service::Service;
use tracing::Span;
use tracing::field::Empty;

use flareapp_core::{EntryPoint, Scope, ScopeFutureExt, WithScope};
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

/// Creates the Flare middleware.
pub fn layer() -> RequestLayer {
    RequestLayer
}

/// A tower layer that wraps a service with [`RequestService`]. Create it with
/// [`layer`].
#[derive(Debug, Clone, Copy, Default)]
pub struct RequestLayer;

impl<S> Layer<S> for RequestLayer {
    type Service = RequestService<S>;

    fn layer(&self, inner: S) -> RequestService<S> {
        RequestService {
            inner,
            framework: detect_framework::<S>(),
        }
    }
}

/// A tower service that runs each request with its own Flare scope and root span.
#[derive(Debug, Clone)]
pub struct RequestService<S> {
    inner: S,
    framework: Option<&'static str>,
}

/// Recognizes the framework from the Rust type of the wrapped service. Under
/// axum's `Router::layer`, that is an axum type like `axum::routing::Route`.
fn detect_framework<S>() -> Option<&'static str> {
    std::any::type_name::<S>()
        .starts_with("axum::")
        .then_some("axum")
}

impl<S, B, R> Service<Request<B>> for RequestService<S>
where
    S: Service<Request<B>, Response = Response<R>>,
{
    type Response = Response<R>;
    type Error = S::Error;
    type Future = ResponseFuture<S::Future>;

    fn poll_ready(&mut self, context: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        self.inner.poll_ready(context)
    }

    fn call(&mut self, request: Request<B>) -> Self::Future {
        let details = RequestDetails::read(&request, self.framework);
        let span = details.span();
        let future = span.in_scope(|| self.inner.call(request));

        ResponseFuture {
            future: future.with_flare_scope(details.into_scope()),
            span,
        }
    }
}

pin_project! {
    /// The response of a [`RequestService`]. Records the status on the request's
    /// span when the response is ready.
    #[derive(Debug)]
    pub struct ResponseFuture<F> {
        #[pin]
        future: WithScope<F>,
        span: Span,
    }
}

impl<F, R, E> Future for ResponseFuture<F>
where
    F: Future<Output = Result<Response<R>, E>>,
{
    type Output = Result<Response<R>, E>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        let result = this.span.in_scope(|| this.future.poll(context));

        match &result {
            Poll::Ready(Ok(response)) => {
                let status = response.status().as_u16();
                this.span.record("http.response.status_code", status);
                if status >= 500 {
                    this.span.record("otel.status_code", "error");
                }
            }
            Poll::Ready(Err(_)) => {
                this.span.record("otel.status_code", "error");
            }
            Poll::Pending => {}
        }

        result
    }
}

/// The parts of a request that Flare sends.
#[derive(Debug)]
struct RequestDetails {
    method: String,
    url: String,
    path: String,
    query: Option<String>,
    scheme: String,
    host: Option<String>,
    route: Option<String>,
    user_agent: Option<String>,
    traceparent: Option<String>,
    headers: Map<String, Value>,
    framework: Option<&'static str>,
}

impl RequestDetails {
    fn read<B>(request: &Request<B>, framework: Option<&'static str>) -> Self {
        let uri = request.uri();
        let headers = request.headers();

        // Servers usually get only the path. The host and scheme come from headers.
        let host = uri
            .host()
            .map(str::to_owned)
            .or_else(|| header(headers, "host"));
        let scheme = uri
            .scheme_str()
            .map(str::to_owned)
            .or_else(|| header(headers, "x-forwarded-proto"))
            .unwrap_or_else(|| "http".to_owned());
        let path_and_query = uri
            .path_and_query()
            .map_or_else(|| uri.path().to_owned(), ToString::to_string);
        let url = match &host {
            Some(host) => format!("{scheme}://{host}{path_and_query}"),
            None => path_and_query,
        };

        Self {
            method: request.method().as_str().to_owned(),
            url,
            path: uri.path().to_owned(),
            query: uri.query().map(str::to_owned),
            scheme,
            host,
            route: route(request),
            user_agent: header(headers, "user-agent"),
            traceparent: header(headers, "traceparent"),
            headers: redacted_headers(headers),
            framework,
        }
    }

    /// The scope of the request: request data as attributes, and the entry point.
    fn into_scope(self) -> Scope {
        let mut entry_point = EntryPoint::web(self.url.clone());
        if let Some(route) = &self.route {
            entry_point = entry_point
                .handler_identifier(format!("{} {route}", self.method))
                .handler_type("axum_route");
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
        if let Some(route) = self.route {
            scope.set_attribute("http.route", route);
        }
        if let Some(framework) = self.framework {
            scope.set_attribute("flare.framework.name", framework);
        }

        scope
    }

    /// The root span of the request. It is always a root (`parent: None`), so a
    /// span around the whole server doesn't swallow every request.
    fn span(&self) -> Span {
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
            http.route = Empty,
            http.response.status_code = Empty,
            flare.framework.name = Empty,
            url.full = %self.url,
            url.path = %self.path,
        );

        if let Some(route) = &self.route {
            span.record("http.route", route.as_str());
        }
        if let Some(framework) = self.framework {
            span.record("flare.framework.name", framework);
        }
        if let Some(traceparent) = &self.traceparent {
            span.set_parent_from_traceparent(traceparent);
        }

        span
    }
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

/// Returns all headers as an object, with lowercase names and sensitive values
/// replaced. A header that appears more than once is joined with `, `.
fn redacted_headers(headers: &HeaderMap) -> Map<String, Value> {
    let mut redacted = Map::new();

    for name in headers.keys() {
        let value = if REDACTED_HEADERS.contains(&name.as_str()) {
            "<CENSORED>".to_owned()
        } else {
            headers
                .get_all(name)
                .iter()
                .map(|value| String::from_utf8_lossy(value.as_bytes()))
                .collect::<Vec<_>>()
                .join(", ")
        };
        redacted.insert(name.as_str().to_owned(), Value::from(value));
    }

    redacted
}

/// The route pattern of the request, like `/users/{id}`, when axum has routed it.
#[cfg(feature = "axum")]
fn route<B>(request: &Request<B>) -> Option<String> {
    request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|path| path.as_str().to_owned())
}

#[cfg(not(feature = "axum"))]
fn route<B>(_request: &Request<B>) -> Option<String> {
    None
}

#[cfg(test)]
mod tests;
