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
//! Each call gets a `rust_http_request` span, and a `traceparent` header so the
//! receiving service continues the trace. Without tracing, calls are sent as they
//! are.
//!
//! With another HTTP client, add the header yourself with
//! `flareapp_tracing::current_traceparent()`.

use async_trait::async_trait;
use http::{Extensions, HeaderValue};
use reqwest::{Request, Response};
use reqwest_middleware::{Middleware, Next};
use tracing::Instrument;
use tracing::field::Empty;

use flareapp_tracing::SpanExt;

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
        let method = request.method().as_str();
        let host = request.url().host_str().unwrap_or_default();
        let span = tracing::info_span!(
            "http request",
            otel.name = %format_args!("{method} {host}"),
            otel.kind = "client",
            otel.status_code = Empty,
            http.request.method = method,
            http.response.status_code = Empty,
            server.address = host,
            url.full = %request.url(),
        );

        // A caller that sets its own `traceparent` keeps it.
        if !request.headers().contains_key("traceparent")
            && let Some(traceparent) = span.traceparent()
            && let Ok(value) = HeaderValue::from_str(&traceparent)
        {
            request.headers_mut().insert("traceparent", value);
        }

        let result = next.run(request, extensions).instrument(span.clone()).await;

        match &result {
            Ok(response) => {
                let status = response.status().as_u16();
                span.record("http.response.status_code", status);
                if status >= 500 {
                    span.record("otel.status_code", "error");
                }
            }
            Err(_) => {
                span.record("otel.status_code", "error");
            }
        }

        result
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::thread;
    use std::time::Duration;

    use reqwest_middleware::ClientWithMiddleware;
    use serde_json::{Value, json};
    use tracing_subscriber::prelude::*;

    use flareapp_core::{Config, Request as FlareRequest, Response as FlareResponse};
    use flareapp_core::{Transport, TransportError};

    use super::*;

    /// The tests share the global Flare client, so they run one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    const TRACEPARENT: &str = "00-5b8efaf69a4d3c2b1e0f6a7b8c9daebf-051a2b3c4d5e6f70-01";

    #[derive(Debug, Clone, Default)]
    struct Recorder {
        requests: Arc<Mutex<Vec<FlareRequest>>>,
    }

    impl Transport for Recorder {
        fn send(&self, request: &FlareRequest) -> Result<FlareResponse, TransportError> {
            self.requests.lock().unwrap().push(request.clone());
            Ok(FlareResponse::new(201))
        }
    }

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

    /// Starts Flare with tracing, runs `call` inside a `checkout` span, and returns
    /// the spans Flare got.
    fn run<F: Future<Output = ()>>(call: F) -> Vec<Value> {
        let _serial: MutexGuard<'_, ()> = SERIAL.lock().unwrap_or_else(PoisonError::into_inner);
        let recorder = Recorder::default();
        let flare = flareapp_core::init(
            Config::new()
                .api_key("secret")
                .traces_sample_rate(1.0)
                .transport(recorder.clone()),
        );

        let subscriber = tracing_subscriber::registry().with(flareapp_tracing::layer());
        tracing::subscriber::with_default(subscriber, || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(call.instrument(tracing::info_span!("checkout")));
        });

        flareapp_core::flush(Duration::from_secs(2));
        drop(flare);

        let requests = recorder.requests.lock().unwrap();
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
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
    fn calls_get_a_rust_http_request_span() {
        let spans = run(async {
            let (url, server) = serve_once("200 OK");
            client().get(&url).send().await.unwrap();
            server.join().unwrap();
        });

        let call = call_span(&spans);
        let root = spans
            .iter()
            .find(|span| span["name"] == "checkout")
            .unwrap();
        assert_eq!(call["name"], "GET 127.0.0.1");
        assert_eq!(call["parentSpanId"], root["spanId"]);
        assert_eq!(
            attribute(call, "flare.span_type"),
            Some(&json!({ "stringValue": "rust_http_request" }))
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
    fn server_errors_mark_the_call_as_failed() {
        let spans = run(async {
            let (url, server) = serve_once("503 Service Unavailable");
            client().get(&url).send().await.unwrap();
            server.join().unwrap();
        });

        assert_eq!(call_span(&spans)["status"]["code"], 2);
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

        assert_eq!(call_span(&spans)["status"]["code"], 2);
    }
}
