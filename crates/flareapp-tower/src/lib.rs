//! Adds Flare to servers that are built on tower, like axum, with one middleware.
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
//!   the user, context and breadcrumbs of one request do not mix with others.
//! - **Sets the entry point**: `web`, with the URL, and with the route like
//!   `GET /users/{id}` when the `axum` feature can read it.
//! - **Detects the framework**: when the wrapped service is an axum type, requests
//!   get `flare.framework.name: axum`. This detection needs no feature. If the
//!   Flare client starts before the app creates the layer, the layer also adds the
//!   framework to the resource, so Flare shows the framework with every error, log
//!   and trace.
//! - **Starts a `request` root span** when tracing is on. The span continues the
//!   trace of an incoming `traceparent` header, records the response status, and
//!   is marked as failed on a 5xx response or an error.
//!
//! The middleware redacts sensitive headers, like `Authorization` and `Cookie`.
//! The docs of [`flareapp_web`](mod@flareapp_web) list these headers.
//!
//! Behind a proxy, the URL has the host and scheme that the client used. The
//! middleware reads them from the `Forwarded`, `X-Forwarded-Host` and
//! `X-Forwarded-Proto` headers, like the actix middleware.
//!
//! With the `axum` feature, the middleware sends the IP address of the client as
//! `client.address`. axum knows the IP address only when the app serves with
//! `into_make_service_with_connect_info::<SocketAddr>()`. Turn this off with
//! `Config::censor_client_ips`.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use http::{HeaderMap, Request, Response};
use pin_project_lite::pin_project;
use tower_layer::Layer;
use tower_service::Service;
use tracing::instrument::Instrumented;
use tracing::{Instrument, Span};

use flareapp_core::{ScopeFutureExt, WithScope};
use flareapp_web::{ClientAddress, RequestDetails};

/// Creates the Flare middleware, a tower layer.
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
        let framework = detect_framework::<S>();
        if let (Some(name), Some(client)) = (framework, flareapp_core::current()) {
            client.set_framework(name, None);
        }

        RequestService { inner, framework }
    }
}

/// A tower service that runs each request with its own Flare scope and root span.
#[derive(Debug, Clone)]
pub struct RequestService<S> {
    inner: S,
    framework: Option<&'static str>,
}

/// Returns the framework, read from the Rust type of the wrapped service. Under
/// the `Router::layer` of axum, the wrapped service is an axum type like
/// `axum::routing::Route`.
///
/// `type_name` is meant for debug output, and its format can change between
/// compiler versions. The test `axum_apps_are_detected` guards this detection.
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
        let (span, scope) = request_details(&request, self.framework).into_span_and_scope();
        let future = span.in_scope(|| self.inner.call(request));

        ResponseFuture {
            future: future.instrument(span.clone()).with_flare_scope(scope),
            span,
        }
    }
}

pin_project! {
    /// The future that [`RequestService`] returns. When the response is ready, the
    /// future records the status on the request span.
    #[derive(Debug)]
    pub struct ResponseFuture<F> {
        #[pin]
        future: WithScope<Instrumented<F>>,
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
        let result = this.future.poll(context);

        match &result {
            Poll::Ready(Ok(response)) => {
                flareapp_web::record_status(this.span, response.status().as_u16());
            }
            Poll::Ready(Err(_)) => flareapp_web::record_failure(this.span),
            Poll::Pending => {}
        }

        result
    }
}

/// Reads the parts of a request that the Flare client sends.
fn request_details<B>(request: &Request<B>, framework: Option<&'static str>) -> RequestDetails {
    let uri = request.uri();
    let headers = request.headers();

    // Servers usually get only the path, so the host and scheme come from headers.
    // OpenTelemetry asks for the host and scheme of the client, which a proxy sends
    // in the `Forwarded` and `X-Forwarded-*` headers.
    let host = forwarded(headers, "host")
        .or_else(|| first_value(headers, "x-forwarded-host"))
        .or_else(|| uri.host().map(str::to_owned))
        .or_else(|| header(headers, "host"));
    let scheme = forwarded(headers, "proto")
        .or_else(|| first_value(headers, "x-forwarded-proto"))
        .or_else(|| uri.scheme_str().map(str::to_owned))
        .unwrap_or_else(|| "http".to_owned());
    // `PathAndQuery` prints an empty path as `/`, like `http://shop.test/?tab=1`.
    // Its `as_str` does not.
    let url = match (&host, uri.path_and_query()) {
        (Some(host), Some(path_and_query)) => format!("{scheme}://{host}{path_and_query}"),
        (Some(host), None) => format!("{scheme}://{host}{}", uri.path()),
        (None, Some(path_and_query)) => path_and_query.to_string(),
        (None, None) => uri.path().to_owned(),
    };

    let mut details = RequestDetails {
        method: request.method().as_str().to_owned(),
        url,
        path: uri.path().to_owned(),
        query: uri.query().map(str::to_owned),
        scheme,
        host,
        route: route(request),
        client_address: client_address(request),
        framework,
        ..RequestDetails::default()
    };
    details.read_headers(
        headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_bytes())),
    );

    details
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

/// Returns the first value of a header that proxies can turn into a list, like
/// `X-Forwarded-Proto: https, http`. The first value comes from the proxy that the
/// client connected to.
fn first_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let value = headers.get(name)?.to_str().ok()?;

    value
        .split(',')
        .next()
        .map(str::trim)
        .filter(|first| !first.is_empty())
        .map(str::to_owned)
}

/// Returns the value of `key`, like `host` or `proto`, from the `Forwarded` header
/// of RFC 7239: `for=192.0.2.60;proto=https;host=shop.test`. When the header has
/// more than one entry, the first entry with `key` wins.
fn forwarded(headers: &HeaderMap, key: &str) -> Option<String> {
    headers
        .get_all("forwarded")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split([',', ';']))
        .find_map(|pair| {
            let (name, value) = pair.split_once('=')?;

            name.trim()
                .eq_ignore_ascii_case(key)
                .then(|| value.trim().trim_matches('"').to_owned())
        })
}

/// Returns the route pattern of the request, like `/users/{id}`, when axum routed
/// the request.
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

/// Returns the IP address of the client, when the app serves with
/// `into_make_service_with_connect_info::<SocketAddr>()`.
#[cfg(feature = "axum")]
fn client_address<B>(request: &Request<B>) -> Option<ClientAddress> {
    let axum::extract::ConnectInfo(address) = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()?;

    flareapp_web::client_address(address.ip())
}

#[cfg(not(feature = "axum"))]
fn client_address<B>(_request: &Request<B>) -> Option<ClientAddress> {
    None
}

#[cfg(test)]
mod tests;
