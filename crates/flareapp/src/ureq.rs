//! The default [`Transport`], built on the `ureq` HTTP client.

use std::time::Duration;

use ureq::tls::{RootCerts, TlsConfig};

use super::{Request, Response, Transport, TransportError};

/// The Flare client reads the response body only in debug mode, so the transport
/// reads at most 16 KB of the body.
const MAX_BODY_BYTES: u64 = 16 * 1024;

/// The default transport, which sends requests with the `ureq` HTTP client.
#[derive(Debug)]
pub(crate) struct UreqTransport {
    agent: ureq::Agent,
}

impl UreqTransport {
    /// Creates a transport whose requests time out after `timeout`.
    ///
    /// The transport checks certificates against the trust store of the operating
    /// system, so local development certificates and company proxies work too.
    pub(crate) fn new(timeout: Duration) -> Self {
        let tls = TlsConfig::builder()
            .root_certs(RootCerts::PlatformVerifier)
            .build();

        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .tls_config(tls)
            .build()
            .new_agent();

        Self { agent }
    }
}

impl Transport for UreqTransport {
    fn send(&self, request: &Request) -> Result<Response, TransportError> {
        let mut builder = self.agent.post(&request.url);
        for (name, value) in &request.headers {
            builder = builder.header(*name, value.as_str());
        }

        let mut response = builder
            .send(request.body.as_slice())
            .map_err(TransportError::new)?;

        let mut result = Response::new(response.status().as_u16());

        if let Some(value) = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
        {
            result = result.with_retry_after_header(value);
        }
        if let Some(value) = response
            .headers()
            .get(request.signal.quota_header())
            .and_then(|value| value.to_str().ok())
        {
            result = result.with_quota_header(value);
        }

        // Reading the body lets ureq reuse the connection for the next request. A
        // read error does not matter, because the status is already known.
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_BODY_BYTES)
            .read_to_vec()
            .unwrap_or_default();

        Ok(result.with_body(body))
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Read as _, Write as _};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    use flareapp_core::{Client, Config};
    use flareapp_otlp::{Span, SpanId, SpanKind, TraceId};

    use super::*;

    /// The answer of Flare when the trace quota of the project is used up.
    const QUOTA_REACHED: &[u8] = b"HTTP/1.1 429 Too Many Requests\r\n\
        x-trace-quota-reached: 1\r\n\
        retry-after: 60\r\n\
        content-length: 0\r\n\
        connection: close\r\n\r\n";

    /// Starts a server that answers every request with [`QUOTA_REACHED`]. Returns
    /// the URL of the server, and the number of requests that the server got.
    fn quota_server() -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&requests);
        thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                read_request(&mut stream);
                counter.fetch_add(1, Ordering::SeqCst);
                let _ = stream.write_all(QUOTA_REACHED);
            }
        });

        (url, requests)
    }

    /// Reads the headers and the body of one request, so the client finished
    /// sending before the server answers.
    fn read_request(stream: &mut TcpStream) {
        let mut reader = BufReader::new(stream);
        let mut length = 0;
        let mut line = String::new();
        while reader.read_line(&mut line).is_ok_and(|read| read > 0) && line != "\r\n" {
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap_or(0);
            }
            line.clear();
        }
        let mut body = vec![0; length];
        let _ = reader.read_exact(&mut body);
    }

    #[test]
    fn a_used_up_quota_drops_the_batch_without_a_retry() {
        let (url, requests) = quota_server();
        let config = Config::new()
            .api_key("secret")
            .endpoint(url)
            .transport(UreqTransport::new(Duration::from_secs(2)));
        let client = Client::start(config).unwrap();

        let span = Span::new(
            TraceId::random(),
            SpanId::random(),
            "checkout",
            SpanKind::Server,
        );
        client.send_trace(vec![span]);

        assert!(client.flush(Duration::from_secs(5)));
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }
}
