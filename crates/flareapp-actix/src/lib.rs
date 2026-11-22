//! Adds Flare to actix-web apps with one middleware.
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
//!   the user, context and breadcrumbs of one request do not mix with others.
//! - **Sets the entry point**: `web`, with the URL, and with the route like
//!   `GET /users/{id}`. Requests also get `flare.framework.name: actix`, and so
//!   does the resource, so Flare shows the framework with every error, log and
//!   trace.
//! - **Reports server errors**: when a handler returns an error that becomes a 5xx
//!   response, the middleware reports the error. Turn this off with
//!   [`Middleware::report_server_errors`].
//! - **Starts a `request` root span** when tracing is on. The span continues the
//!   trace of an incoming `traceparent` header, records the response status, and
//!   is marked as failed on a 5xx response.
//!
//! The middleware redacts sensitive headers, like `Authorization` and `Cookie`.
//! The docs of [`flareapp_web`](mod@flareapp_web) list these headers.
//!
//! The middleware sends the IP address of the connection as `client.address`.
//! Behind a proxy, this is the address of the proxy. Turn this off with
//! `Config::censor_client_ips`.

use std::error::Error as StdError;
use std::future::{Future, Ready, ready};
use std::io;
use std::panic::Location;
use std::pin::Pin;

use actix_web::Error;
use actix_web::dev::{Service, ServiceRequest, ServiceResponse, Transform, forward_ready};
use tracing::{Instrument, Span};

use flareapp_core::{Report, ScopeFutureExt};
use flareapp_web::RequestDetails;

/// Creates the Flare middleware. Add the middleware to your app with `App::wrap`.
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
    /// Turns the reports of server errors on or off. The default is on.
    ///
    /// When this setting is on, the middleware reports each handler error that
    /// becomes a 5xx response. The report has the request data.
    ///
    /// `actix_web::Error` hides the type of the error inside, so the exception
    /// class is the name at the start of the `Debug` output of the error, like a
    /// struct or enum variant name. A `std::io::Error` gets its real type name, like
    /// `std::io::error::Error`. The stack trace shows where the middleware got
    /// the error, not where the handler created the error.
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
/// [`Middleware`] creates this service.
#[derive(Debug)]
pub struct MiddlewareService<S> {
    service: S,
    report_server_errors: bool,
}

/// The future that [`MiddlewareService`] returns.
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
        let (span, scope) = request_details(&request).into_span_and_scope();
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
            .instrument(span)
            .with_flare_scope(scope),
        )
    }
}

/// Reads the parts of a request that the Flare client sends.
fn request_details(request: &ServiceRequest) -> RequestDetails {
    // actix reads the scheme and host from the URL, the `Forwarded` and
    // `X-Forwarded-*` headers, or the `Host` header. `connection_info` returns a
    // `Ref` into the request, so the block copies both values and drops the `Ref`.
    let (scheme, host) = {
        let info = request.connection_info();
        (info.scheme().to_owned(), info.host().to_owned())
    };
    let path_and_query = request
        .uri()
        .path_and_query()
        .map_or("/", |path_and_query| path_and_query.as_str());
    let query = request.uri().query().filter(|query| !query.is_empty());

    let mut details = RequestDetails {
        method: request.method().as_str().to_owned(),
        url: format!("{scheme}://{host}{path_and_query}"),
        path: request.path().to_owned(),
        query: query.map(str::to_owned),
        scheme,
        host: Some(host),
        route: request.match_pattern(),
        client_address: request
            .peer_addr()
            .and_then(|address| flareapp_web::client_address(address.ip())),
        framework: Some("actix"),
        ..RequestDetails::default()
    };
    details.read_headers(
        request
            .headers()
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_bytes())),
    );

    details
}

/// Records the response status on the request span, and reports the error of a
/// 5xx response.
fn finish<B>(span: &Span, result: &Result<ServiceResponse<B>, Error>, report_server_errors: bool) {
    let (status, error) = match result {
        Ok(response) => (response.status(), response.response().error()),
        Err(error) => (error.error_response().status(), Some(error)),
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

    let mut report = Report::from_erased_error(handler_error(error), Location::caller());
    report.set_frames(flareapp_backtrace::capture(&client));
    client.send_report(report);
}

/// Returns the error of the handler that `error` holds, for
/// [`Report::from_erased_error`].
///
/// `actix_web::Error` hides the type of the error inside. A `std::io::Error` is
/// common enough to look for, so the report gets its real type name. Other errors
/// stay inside `actix_web::Error`, which prints the `Debug` output of the error
/// inside. The class is then the name at the start of that output, like
/// `PaymentFailed`.
fn handler_error(error: &Error) -> &(dyn StdError + 'static) {
    match error.as_error::<io::Error>() {
        Some(io_error) => io_error,
        None => error,
    }
}

#[cfg(test)]
mod tests;
