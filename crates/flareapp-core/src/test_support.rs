use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use flareapp_otlp::{Span, SpanId, SpanKind, TraceId};

use crate::transport::{Request, Response, Transport, TransportError};

/// A fake transport for tests.
///
/// It stores every request it gets. It answers with the responses queued by
/// `respond_with` and `fail_with`, in order. When no responses are queued, it
/// answers `201 Created`.
#[derive(Debug, Clone, Default)]
pub(crate) struct FakeTransport {
    state: Arc<Mutex<State>>,
}

#[derive(Debug, Default)]
struct State {
    requests: Vec<Request>,
    responses: VecDeque<Result<Response, String>>,
}

impl FakeTransport {
    /// Queues a response. Queued responses answer requests in order.
    pub(crate) fn respond_with(&self, response: Response) -> &Self {
        self.state.lock().unwrap().responses.push_back(Ok(response));
        self
    }

    /// Queues a failure, as if the connection broke.
    pub(crate) fn fail_with(&self, error: &str) -> &Self {
        self.state
            .lock()
            .unwrap()
            .responses
            .push_back(Err(error.to_owned()));
        self
    }

    /// Returns a copy of all requests received so far.
    pub(crate) fn requests(&self) -> Vec<Request> {
        self.state.lock().unwrap().requests.clone()
    }

    /// Waits until at least `count` requests have arrived, or until `timeout` has
    /// passed. Returns the requests received so far.
    pub(crate) fn wait_for_requests(&self, count: usize, timeout: Duration) -> Vec<Request> {
        let deadline = Instant::now() + timeout;
        loop {
            let requests = self.requests();
            if requests.len() >= count || Instant::now() > deadline {
                return requests;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Transport for FakeTransport {
    fn send(&self, request: &Request) -> Result<Response, TransportError> {
        let mut state = self.state.lock().unwrap();
        state.requests.push(request.clone());

        match state.responses.pop_front() {
            Some(Ok(response)) => Ok(response),
            Some(Err(error)) => Err(TransportError::new(error)),
            None => Ok(Response::new(201)),
        }
    }
}

/// Parses the JSON body of a request.
pub(crate) fn json(request: &Request) -> serde_json::Value {
    serde_json::from_slice(&request.body).unwrap()
}

/// Returns a short span without a parent.
pub(crate) fn span() -> Span {
    Span::new(
        TraceId::random(),
        SpanId::random(),
        None,
        "test",
        SpanKind::Internal,
        1,
        2,
    )
}
