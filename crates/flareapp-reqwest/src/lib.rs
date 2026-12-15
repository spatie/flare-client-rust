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
//! The URL on the span has no user name, password or sensitive query parameter
//! values. See `flareapp_web::redact_url` and
//! [`Config::censor_query_parameters`](flareapp_core::Config::censor_query_parameters).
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

    use flareapp_core::test_support::{
        self, TRACEPARENT, json_attribute, json_attributes, span_named, string_value,
    };

    use super::*;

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
        // Laravel for Rust turns on the `rustls-no-provider` feature of reqwest, and
        // a build of the whole workspace turns that feature on here too. reqwest
        // then needs a crypto provider, which a Laravel app installs at startup.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

        reqwest_middleware::ClientBuilder::new(reqwest::Client::new())
            .with(TracePropagation)
            .build()
    }

    /// Starts the Flare client with tracing, runs `call` inside a `checkout` span,
    /// and returns the spans that the Flare client sent.
    fn run<F: Future<Output = ()>>(call: F) -> Vec<Value> {
        let transport = test_support::run_traced(
            flareapp_tracing::layer(),
            |config| config,
            || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(call.instrument(tracing::info_span!("checkout")));
            },
        );

        transport.spans()
    }

    /// Answers one `GET` call with `status`, and returns the spans that the Flare
    /// client sent.
    fn spans_of_a_call(status: &'static str) -> Vec<Value> {
        let (url, server) = serve_once(status);

        let spans = run(async {
            client().get(&url).send().await.unwrap();
        });
        server.join().unwrap();

        spans
    }

    /// Returns the span of the outgoing call, a client span.
    fn call_span(spans: &[Value]) -> &Value {
        spans.iter().find(|span| span["kind"] == 3).unwrap()
    }

    #[test]
    fn call_spans_are_named_after_the_method() {
        assert_eq!(call_span(&spans_of_a_call("200 OK"))["name"], "GET");
    }

    #[test]
    fn call_spans_are_children_of_the_current_span() {
        let spans = spans_of_a_call("200 OK");

        let root = span_named(&spans, "checkout");
        assert_eq!(call_span(&spans)["parentSpanId"], root["spanId"]);
    }

    #[test]
    fn call_spans_get_the_request_data() {
        let (url, server) = serve_once("200 OK");

        let spans = run(async {
            client().get(&url).send().await.unwrap();
        });
        server.join().unwrap();

        let mut attributes = json_attributes(call_span(&spans));
        // The port of the test server changes on every run, so a port that
        // matches the server becomes `[port]`. The line number changes when the
        // code moves.
        let port = reqwest::Url::parse(&url).unwrap().port().unwrap();
        let replacements = [
            (
                "server.port",
                json!({ "intValue": port }),
                json!({ "intValue": "[port]" }),
            ),
            (
                "url.full",
                string_value(&url),
                string_value(&url.replace(&port.to_string(), "[port]")),
            ),
        ];
        for (key, real, placeholder) in replacements {
            if attributes[key] == real {
                attributes[key] = placeholder;
            }
        }
        let line = attributes
            .get_mut("code.line.number")
            .expect("the call span has no `code.line.number` attribute");
        *line = json!({ "intValue": "[line]" });

        insta::assert_snapshot!(test_support::snapshot_json(&attributes));
    }

    #[test]
    fn calls_send_the_traceparent_of_their_span() {
        let (url, server) = serve_once("200 OK");

        let spans = run(async {
            client().get(&url).send().await.unwrap();
        });
        let received = server.join().unwrap();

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
        let (url, server) = serve_once("200 OK");

        run(async {
            client()
                .get(&url)
                .header("traceparent", TRACEPARENT)
                .send()
                .await
                .unwrap();
        });
        let received = server.join().unwrap();

        assert_eq!(received.as_deref(), Some(TRACEPARENT));
    }

    /// Calls a URL with a user name, a password and a signature, and returns the
    /// `url.full` of the call span.
    fn signed_call_url() -> String {
        let (url, server) = serve_once("200 OK");
        let mut url = reqwest::Url::parse(&url).unwrap();
        url.set_username("me").unwrap();
        url.set_password(Some("secret")).unwrap();
        url.set_query(Some("X-Amz-Signature=abc&token=secret&page=2"));

        let spans = run(async {
            client()
                .execute(Request::new(reqwest::Method::GET, url))
                .await
                .unwrap();
        });
        server.join().unwrap();

        json_attribute(call_span(&spans), "url.full").unwrap()["stringValue"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn user_names_and_passwords_are_redacted() {
        let url = signed_call_url();

        assert!(url.starts_with("http://REDACTED:REDACTED@"), "{url}");
    }

    #[test]
    fn signed_urls_are_redacted() {
        let url = signed_call_url();

        assert!(
            url.ends_with("/orders?X-Amz-Signature=REDACTED&token=REDACTED&page=2"),
            "{url}"
        );
    }

    #[test]
    fn server_errors_mark_the_call_as_failed() {
        assert_eq!(
            call_span(&spans_of_a_call("503 Service Unavailable"))["status"]["code"],
            2
        );
    }

    #[test]
    fn server_errors_get_the_status_as_error_type() {
        let spans = spans_of_a_call("503 Service Unavailable");

        assert_eq!(
            json_attribute(call_span(&spans), "error.type"),
            Some(&string_value("503"))
        );
    }

    #[test]
    fn client_errors_mark_the_call_as_failed() {
        assert_eq!(
            call_span(&spans_of_a_call("404 Not Found"))["status"]["code"],
            2
        );
    }

    #[test]
    fn client_errors_get_the_status_as_error_type() {
        let spans = spans_of_a_call("404 Not Found");

        assert_eq!(
            json_attribute(call_span(&spans), "error.type"),
            Some(&string_value("404"))
        );
    }

    /// Sends a `PURGE` call, a method that OpenTelemetry does not know, and
    /// returns the call span.
    fn unknown_method_span() -> Value {
        let (url, server) = serve_once("200 OK");
        let method = reqwest::Method::from_bytes(b"PURGE").unwrap();

        let spans = run(async {
            client().request(method, &url).send().await.unwrap();
        });
        server.join().unwrap();

        call_span(&spans).clone()
    }

    #[test]
    fn unknown_methods_are_named_http() {
        assert_eq!(unknown_method_span()["name"], "HTTP");
    }

    #[test]
    fn unknown_methods_have_the_method_other() {
        assert_eq!(
            json_attribute(&unknown_method_span(), "http.request.method"),
            Some(&string_value("_OTHER"))
        );
    }

    #[test]
    fn unknown_methods_keep_the_original_method() {
        assert_eq!(
            json_attribute(&unknown_method_span(), "http.request.method_original"),
            Some(&string_value("PURGE"))
        );
    }

    #[test]
    fn successful_calls_keep_the_status_unset() {
        let spans = spans_of_a_call("200 OK");

        assert_eq!(call_span(&spans)["status"]["code"], 0);
    }

    /// Calls a port that refuses the connection, and returns the call span.
    fn refused_call_span() -> Value {
        // A port that was free a moment ago refuses the connection.
        let url = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}/orders", listener.local_addr().unwrap())
        };

        let spans = run(async {
            let result = client().get(&url).send().await;
            assert!(result.is_err(), "{result:?}");
        });

        call_span(&spans).clone()
    }

    #[test]
    fn connection_errors_mark_the_call_as_failed() {
        assert_eq!(refused_call_span()["status"]["code"], 2);
    }

    #[test]
    fn connection_errors_get_the_error_kind_as_error_type() {
        assert_eq!(
            json_attribute(&refused_call_span(), "error.type"),
            Some(&string_value("connect"))
        );
    }
}
