//! Continues Flare traces in outgoing reqwest calls.
//!
//! reqwest has no middleware of its own. [`TracePropagation`] is a middleware for
//! the `reqwest-middleware` crate:
//!
//! ```no_run
//! let client = reqwest_middleware::ClientBuilder::new(reqwest::Client::new())
//!     .with(flareapp_reqwest::TracePropagation)
//!     .build();
//! ```
//!
//! Each call gets an `http_client` span, and a `traceparent` header so that the
//! receiving service continues the trace. When tracing is off, the middleware
//! sends the call unchanged.
//!
//! The URL on the span has no user name, password or URL signature. See
//! `flareapp_web::redact_url`.
//!
//! With another HTTP client, add the header yourself with
//! `flareapp_tracing::current_traceparent()`.

use async_trait::async_trait;
use http::{Extensions, HeaderValue};
use reqwest::{Request, Response};
use reqwest_middleware::{Middleware, Next};
use tracing::field::Empty;
use tracing::{Instrument, Span};

use flareapp_tracing::SpanExt;
use flareapp_web::{OTHER, known_method};

/// A `reqwest-middleware` middleware that adds a span and a `traceparent` header to
/// every call.
#[derive(Debug, Clone, Copy, Default)]
pub struct TracePropagation;

#[async_trait]
impl Middleware for TracePropagation {
    async fn handle(
        &self,
        mut request: Request,
        extensions: &mut Extensions,
        next: Next<'_>,
    ) -> reqwest_middleware::Result<Response> {
        let span = client_span(&request);
        add_traceparent(&mut request, &span);

        let result = next.run(request, extensions).instrument(span.clone()).await;
        record_outcome(&span, &result);

        result
    }
}

/// Returns the `http_client` span of a call. The span has no status yet.
fn client_span(request: &Request) -> Span {
    let original_method = request.method().as_str();
    let method = known_method(original_method);
    let url = request.url();
    // OpenTelemetry names client spans after the method, unless a URL template
    // is known. A name with the host or the path gives many span names.
    let name = if method == OTHER { "HTTP" } else { method };

    tracing::info_span!(
        "http request",
        otel.name = name,
        otel.kind = "client",
        otel.status_code = Empty,
        http.request.method = method,
        http.request.method_original = (method != original_method).then_some(original_method),
        http.response.status_code = Empty,
        error.type = Empty,
        server.address = url.host_str().unwrap_or_default(),
        server.port = url.port_or_known_default(),
        url.full = flareapp_web::redact_url(url.as_str()),
    )
}

/// Adds the `traceparent` header of `span` to the call, so the receiving service
/// continues the trace.
fn add_traceparent(request: &mut Request, span: &Span) {
    // A caller that sets its own `traceparent` keeps it.
    if !request.headers().contains_key("traceparent")
        && let Some(traceparent) = span.traceparent()
        && let Ok(value) = HeaderValue::from_str(&traceparent)
    {
        request.headers_mut().insert("traceparent", value);
    }
}

/// Records the response status on `span`, and marks the span as failed when the
/// call got an error status or no response.
fn record_outcome(span: &Span, result: &reqwest_middleware::Result<Response>) {
    let error_type = match result {
        Ok(response) => {
            let status = response.status();
            span.record("http.response.status_code", status.as_u16());
            // OpenTelemetry marks 4xx as an error on client spans, unlike on server spans.
            (status.is_client_error() || status.is_server_error())
                .then(|| status.as_str().to_owned())
        }
        Err(error) => Some(error_kind(error).to_owned()),
    };
    if let Some(error_type) = error_type {
        span.record("otel.status_code", "error");
        span.record("error.type", error_type);
    }
}

/// Returns a short name for why a call got no response, for `error.type`.
fn error_kind(error: &reqwest_middleware::Error) -> &'static str {
    let reqwest_middleware::Error::Reqwest(error) = error else {
        return OTHER;
    };

    if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect"
    } else if error.is_redirect() {
        "redirect"
    } else if error.is_body() {
        "body"
    } else if error.is_decode() {
        "decode"
    } else if error.is_request() {
        "request"
    } else {
        OTHER
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread;

    use reqwest_middleware::ClientWithMiddleware;
    use serde_json::{Value, json};
    use tracing_subscriber::prelude::*;

    use flareapp_core::test_support;

    use super::*;

    const TRACEPARENT: &str = "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01";

    /// Answers one HTTP request with `status`. Returns the URL to call, and the
    /// server thread, which returns the `traceparent` header it got.
    fn serve_once(status: &'static str) -> (String, thread::JoinHandle<Option<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/orders", listener.local_addr().unwrap());

        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut traceparent = None;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.strip_prefix("traceparent: ") {
                    traceparent = Some(value.trim().to_owned());
                }
            }
            let mut stream = stream;
            let response =
                format!("HTTP/1.1 {status}\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok");
            stream.write_all(response.as_bytes()).unwrap();

            traceparent
        });

        (url, server)
    }

    fn client() -> ClientWithMiddleware {
        reqwest_middleware::ClientBuilder::new(reqwest::Client::new())
            .with(TracePropagation)
            .build()
    }

    /// Starts the Flare client with tracing, runs `call` inside a `checkout` span,
    /// and returns the spans that the Flare client sent.
    fn run<F: Future<Output = ()>>(call: F) -> Vec<Value> {
        let transport = test_support::run(
            |config| config.traces_sample_rate(1.0),
            || {
                let subscriber = tracing_subscriber::registry().with(flareapp_tracing::layer());
                tracing::subscriber::with_default(subscriber, || {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap()
                        .block_on(call.instrument(tracing::info_span!("checkout")));
                });
            },
        );

        let body = &transport.bodies("/v1/traces")[0];

        body["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .unwrap()
            .clone()
    }

    /// Returns the span of the outgoing call, a client span.
    fn call_span(spans: &[Value]) -> &Value {
        spans.iter().find(|span| span["kind"] == 3).unwrap()
    }

    fn attribute<'a>(span: &'a Value, key: &str) -> Option<&'a Value> {
        span["attributes"]
            .as_array()?
            .iter()
            .find(|attribute| attribute["key"] == key)
            .map(|attribute| &attribute["value"])
    }

    #[test]
    fn calls_get_an_http_client_span() {
        let mut url = String::new();
        let spans = run(async {
            let server;
            (url, server) = serve_once("200 OK");
            client().get(&url).send().await.unwrap();
            server.join().unwrap();
        });

        let call = call_span(&spans);
        let root = spans
            .iter()
            .find(|span| span["name"] == "checkout")
            .unwrap();
        assert_eq!(call["name"], "GET");
        assert_eq!(call["parentSpanId"], root["spanId"]);
        assert_eq!(
            attribute(call, "server.address"),
            Some(&json!({ "stringValue": "127.0.0.1" }))
        );
        let port = reqwest::Url::parse(&url).unwrap().port().unwrap();
        assert_eq!(
            attribute(call, "server.port"),
            Some(&json!({ "intValue": port }))
        );
        assert_eq!(attribute(call, "error.type"), None);
        assert_eq!(
            attribute(call, "flare.span_type"),
            Some(&json!({ "stringValue": "http_client" }))
        );
        assert_eq!(
            attribute(call, "http.response.status_code"),
            Some(&json!({ "intValue": 200 }))
        );
    }

    #[test]
    fn calls_send_the_traceparent_of_their_span() {
        let mut received = None;

        let spans = run(async {
            let (url, server) = serve_once("200 OK");
            client().get(&url).send().await.unwrap();
            received = server.join().unwrap();
        });

        let call = call_span(&spans);
        let expected = format!(
            "00-{}-{}-01",
            call["traceId"].as_str().unwrap(),
            call["spanId"].as_str().unwrap()
        );
        assert_eq!(received, Some(expected));
    }

    #[test]
    fn callers_keep_their_own_traceparent() {
        let mut received = None;

        run(async {
            let (url, server) = serve_once("200 OK");
            client()
                .get(&url)
                .header("traceparent", TRACEPARENT)
                .send()
                .await
                .unwrap();
            received = server.join().unwrap();
        });

        assert_eq!(received.as_deref(), Some(TRACEPARENT));
    }

    #[test]
    fn signed_urls_are_redacted() {
        let spans = run(async {
            let (url, server) = serve_once("200 OK");
            let mut url = reqwest::Url::parse(&url).unwrap();
            url.set_username("me").unwrap();
            url.set_password(Some("secret")).unwrap();
            url.set_query(Some("X-Amz-Signature=abc&page=2"));
            let request = Request::new(reqwest::Method::GET, url);
            client().execute(request).await.unwrap();
            server.join().unwrap();
        });

        let url = attribute(call_span(&spans), "url.full").unwrap()["stringValue"]
            .as_str()
            .unwrap();
        assert_eq!(url.split_once('@').unwrap().0, "http://REDACTED:REDACTED");
        assert!(
            url.ends_with("/orders?X-Amz-Signature=REDACTED&page=2"),
            "{url}"
        );
    }

    #[test]
    fn server_errors_mark_the_call_as_failed() {
        let spans = run(async {
            let (url, server) = serve_once("503 Service Unavailable");
            client().get(&url).send().await.unwrap();
            server.join().unwrap();
        });

        let call = call_span(&spans);
        assert_eq!(call["status"]["code"], 2);
        assert_eq!(
            attribute(call, "error.type"),
            Some(&json!({ "stringValue": "503" }))
        );
    }

    #[test]
    fn client_errors_mark_the_call_as_failed() {
        let spans = run(async {
            let (url, server) = serve_once("404 Not Found");
            client().get(&url).send().await.unwrap();
            server.join().unwrap();
        });

        let call = call_span(&spans);
        assert_eq!(call["status"]["code"], 2);
        assert_eq!(
            attribute(call, "error.type"),
            Some(&json!({ "stringValue": "404" }))
        );
    }

    #[test]
    fn unknown_methods_are_named_http() {
        let spans = run(async {
            let (url, server) = serve_once("200 OK");
            let method = reqwest::Method::from_bytes(b"PURGE").unwrap();
            client().request(method, &url).send().await.unwrap();
            server.join().unwrap();
        });

        let call = call_span(&spans);
        assert_eq!(call["name"], "HTTP");
        assert_eq!(
            attribute(call, "http.request.method"),
            Some(&json!({ "stringValue": "_OTHER" }))
        );
        assert_eq!(
            attribute(call, "http.request.method_original"),
            Some(&json!({ "stringValue": "PURGE" }))
        );
    }

    #[test]
    fn successful_calls_keep_the_status_unset() {
        let spans = run(async {
            let (url, server) = serve_once("200 OK");
            client().get(&url).send().await.unwrap();
            server.join().unwrap();
        });

        assert_eq!(call_span(&spans)["status"]["code"], 0);
    }

    #[test]
    fn connection_errors_mark_the_call_as_failed() {
        let spans = run(async {
            // A port that was free a moment ago refuses the connection.
            let url = {
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                format!("http://{}/orders", listener.local_addr().unwrap())
            };
            assert!(client().get(&url).send().await.is_err());
        });

        let call = call_span(&spans);
        assert_eq!(call["status"]["code"], 2);
        assert_eq!(
            attribute(call, "error.type"),
            Some(&json!({ "stringValue": "connect" }))
        );
    }
}
