//! actix-web middleware for Flare.
//!
//! ```no_run
//! use actix_web::{App, HttpServer, web};
//!
//! # async fn run() -> std::io::Result<()> {
//! HttpServer::new(|| {
//!     App::new()
//!         .wrap(flareapp_actix::middleware())
//!         .route("/users/{id}", web::get().to(|| async { "ok" }))
//! })
//! .bind(("127.0.0.1", 8080))?
//! .run()
//! .await
//! # }
//! ```
//!
//! For each request, the middleware:
//!
//! - **Gives the request its own scope**, so error reports get the request data, and
//!   the user, context and breadcrumbs of one request don't mix with others.
//! - **Sets the entry point**: `web`, with the URL, and with the route like
//!   `GET /users/{id}`. Requests also get `flare.framework.name: actix`, and so
//!   does the resource, so Flare shows the framework with every error, log and
//!   trace.
//! - **Reports server errors**: when a handler returns an error that becomes a 5xx
//!   response, the error is reported. Turn this off with
//!   [`Middleware::report_server_errors`].
//! - **Starts a `request` root span** when tracing is on. It continues the trace
//!   of an incoming `traceparent` header, records the response status, and marks
//!   the span as failed on a 5xx response.
//!
//! Sensitive headers are redacted: `Authorization`, `Cookie`, `Set-Cookie`,
//! `API-KEY`, `X-CSRF-TOKEN` and `X-XSRF-TOKEN`.
//!
//! The IP address of the client is sent as `client.address`. It is the address
//! of the connection, so behind a proxy it is the address of the proxy. Turn it
//! off with `Config::censor_client_ips`.

use std::error::Error as StdError;
use std::future::{Future, Ready, ready};
use std::panic::Location;
use std::pin::Pin;

use actix_web::Error;
use actix_web::dev::{Service, ServiceRequest, ServiceResponse, Transform, forward_ready};
use actix_web::http::header::HeaderMap;
use tracing::{Instrument, Span};

use flareapp_core::{Report, ScopeFutureExt};
use flareapp_web::RequestDetails;

/// Creates the Flare middleware. Add it to your app with `App::wrap`.
pub fn middleware() -> Middleware {
    Middleware {
        report_server_errors: true,
    }
}

/// The actix-web middleware that wraps a service with [`MiddlewareService`].
/// Create it with [`middleware`].
#[derive(Debug, Clone, Copy)]
#[must_use]
pub struct Middleware {
    report_server_errors: bool,
}

impl Middleware {
    /// Reports the error of a handler when it becomes a 5xx response. On by
    /// default.
    ///
    /// The report has the request data. Its exception class is the struct or enum
    /// variant name of the error, from its `Debug` output, because
    /// `actix_web::Error` hides the type of the error inside. The stack trace shows
    /// where the middleware got the error, not where the handler made it.
    pub fn report_server_errors(mut self, report_server_errors: bool) -> Self {
        self.report_server_errors = report_server_errors;
        self
    }
}

impl Default for Middleware {
    fn default() -> Self {
        middleware()
    }
}

impl<S, B> Transform<S, ServiceRequest> for Middleware
where
    S: Service<ServiceRequest, Response = ServiceResponse<B>, Error = Error> + 'static,
    S::Future: 'static,
    B: 'static,
{
    type Response = ServiceResponse<B>;
    type Error = Error;
    type Transform = MiddlewareService<S>;
    type InitError = ();
    type Future = Ready<Result<MiddlewareService<S>, ()>>;

    fn new_transform(&self, service: S) -> Self::Future {
        if let Some(client) = flareapp_core::current() {
            client.set_framework("actix", None);
        }

        ready(Ok(MiddlewareService {
            service,
            report_server_errors: self.report_server_errors,
        }))
    }
}

/// An actix service that runs each request with its own Flare scope and root span.
/// The [`Middleware`] creates it.
#[derive(Debug)]
pub struct MiddlewareService<S> {
    service: S,
    report_server_errors: bool,
}

/// The response of a [`MiddlewareService`].
pub type ResponseFuture<B> = Pin<Box<dyn Future<Output = Result<ServiceResponse<B>, Error>>>>;

impl<S, B> Service<ServiceRequest> for MiddlewareService<S>
where
    S: Service<ServiceRequest, Response = ServiceResponse<B>, Error = Error>,
    S::Future: 'static,
    B: 'static,
{
    type Response = ServiceResponse<B>;
    type Error = Error;
    type Future = ResponseFuture<B>;

    forward_ready!(service);

    fn call(&self, request: ServiceRequest) -> Self::Future {
        let details = request_details(&request);
        let span = details.span();
        let future = span.in_scope(|| self.service.call(request));
        let report_server_errors = self.report_server_errors;
        let request_span = span.clone();

        // The scope and the span are also active while a server error is reported,
        // so the report gets the request data and becomes a span event.
        Box::pin(
            async move {
                let result = future.await;
                finish(&request_span, &result, report_server_errors);
                result
            }
            .with_flare_scope(details.into_scope())
            .instrument(span),
        )
    }
}

/// Reads the parts of a request that Flare sends.
fn request_details(request: &ServiceRequest) -> RequestDetails {
    let headers = request.headers();
    // actix reads the scheme and host from the URL, the `Forwarded` and
    // `X-Forwarded-*` headers, or the `Host` header.
    let (scheme, host) = {
        let info = request.connection_info();
        (info.scheme().to_owned(), info.host().to_owned())
    };
    let path_and_query = request
        .uri()
        .path_and_query()
        .map_or("/", |path_and_query| path_and_query.as_str());
    let query = request.query_string();

    RequestDetails {
        method: request.method().as_str().to_owned(),
        url: format!("{scheme}://{host}{path_and_query}"),
        path: request.path().to_owned(),
        query: (!query.is_empty()).then(|| query.to_owned()),
        scheme,
        host: Some(host),
        route: request.match_pattern(),
        user_agent: header(headers, "user-agent"),
        client_address: request
            .peer_addr()
            .and_then(|address| flareapp_web::client_address(address.ip())),
        traceparent: header(headers, "traceparent"),
        headers: flareapp_web::redact_headers(
            headers
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_bytes())),
        ),
        framework: Some("actix"),
    }
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

/// Records the response status on the request span, and reports the error of a
/// 5xx response.
fn finish<B>(span: &Span, result: &Result<ServiceResponse<B>, Error>, report_server_errors: bool) {
    let (status, error) = match result {
        Ok(response) => (response.status(), response.response().error()),
        Err(error) => {
            flareapp_web::record_failure(span);
            (error.error_response().status(), Some(error))
        }
    };

    flareapp_web::record_status(span, status.as_u16());

    if report_server_errors
        && status.is_server_error()
        && let Some(error) = error
    {
        report(error);
    }
}

fn report(error: &Error) {
    let Some(client) = flareapp_core::current() else {
        return;
    };

    // As a `dyn Error`, the report takes its exception class from the `Debug`
    // output, which `actix_web::Error` passes on from the error inside.
    let error: &(dyn StdError + 'static) = error;
    let mut report = Report::from_error(error, Location::caller());
    report.set_frames(flareapp_backtrace::capture(&client));
    client.send_report(report);
}

#[cfg(test)]
mod tests;
