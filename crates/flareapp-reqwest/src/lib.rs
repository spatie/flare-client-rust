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
use flareapp_tracing::SpanExt;
use http::{Extensions, HeaderValue};
use reqwest::{Request, Response};
use reqwest_middleware::{Middleware, Next};
use tracing::Instrument;
use tracing::field::Empty;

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
        let method = request.method().as_str().to_owned();
        let host = request.url().host_str().unwrap_or_default().to_owned();
        let span = tracing::info_span!(
            "http request",
            otel.name = %format!("{method} {host}"),
            otel.kind = "client",
            otel.status_code = Empty,
            http.request.method = %method,
            http.response.status_code = Empty,
            server.address = %host,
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
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    use flareapp_core::{Config, Request as FlareRequest, Response as FlareResponse};
    use flareapp_core::{Transport, TransportError};
    use serde_json::{Value, json};
    use tracing_subscriber::prelude::*;

    use super::*;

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

    /// Answers one HTTP request with 200, and returns its `traceparent` header.
    fn serve_once(listener: TcpListener) -> thread::JoinHandle<Option<String>> {
        thread::spawn(move || {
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
            stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok")
                .unwrap();
            traceparent
        })
    }

    fn attribute<'a>(span: &'a Value, key: &str) -> Option<&'a Value> {
        span["attributes"]
            .as_array()?
            .iter()
            .find(|attribute| attribute["key"] == key)
            .map(|attribute| &attribute["value"])
    }

    #[tokio::test(flavor = "current_thread")]
    async fn calls_get_a_span_and_a_traceparent() {
        let recorder = Recorder::default();
        let flare = flareapp_core::init(
            Config::new()
                .api_key("secret")
                .traces_sample_rate(1.0)
                .transport(recorder.clone()),
        );
        let subscriber = tracing_subscriber::registry().with(flareapp_tracing::layer());
        let _default = tracing::subscriber::set_default(subscriber);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/orders", listener.local_addr().unwrap());
        let server = serve_once(listener);

        let client = reqwest_middleware::ClientBuilder::new(reqwest::Client::new())
            .with(TracePropagation)
            .build();
        let root = tracing::info_span!("checkout");
        let response = client.get(&url).send().instrument(root).await.unwrap();
        assert_eq!(response.status(), 200);

        let traceparent = server.join().unwrap().unwrap();
        flareapp_core::flush(Duration::from_secs(2));
        drop(flare);

        let requests = recorder.requests.lock().unwrap();
        let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
        let spans = body["resourceSpans"][0]["scopeSpans"][0]["spans"]
            .as_array()
            .unwrap();
        let call = spans.iter().find(|span| span["kind"] == 3).unwrap();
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
        assert_eq!(
            traceparent,
            format!(
                "00-{}-{}-01",
                call["traceId"].as_str().unwrap(),
                call["spanId"].as_str().unwrap()
            )
        );
    }
}
