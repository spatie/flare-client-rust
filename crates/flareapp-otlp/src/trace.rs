use std::borrow::Cow;

use serde::{Serialize, Serializer};

use crate::{InstrumentationScope, KeyValue, Resource, SpanId, TraceId};

/// What role a span plays, like handling an incoming request (`Server`) or making
/// an outgoing call (`Client`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SpanKind {
    /// Work inside the application, like rendering a view.
    Internal = 1,
    /// Handling an incoming request.
    Server = 2,
    /// Making an outgoing call, like a database query or an HTTP request.
    Client = 3,
    /// Putting a message on a queue.
    Producer = 4,
    /// Handling a message from a queue.
    Consumer = 5,
}

impl Serialize for SpanKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(*self as u8)
    }
}

/// Whether the operation of a span succeeded.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum StatusCode {
    /// Nobody marked the span. This is the default.
    #[default]
    Unset = 0,
    /// The operation succeeded.
    Ok = 1,
    /// The operation failed.
    Error = 2,
}

impl Serialize for StatusCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u8(*self as u8)
    }
}

/// The status of a span, with an optional message that explains an error.
#[derive(Debug, Default, Clone, PartialEq, Serialize)]
pub struct Status {
    /// Explains what went wrong. Set it only with [`StatusCode::Error`], because
    /// OpenTelemetry ignores it with other codes. The encoders do not check this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Whether the operation succeeded.
    pub code: StatusCode,
}

/// Something that happened at one moment inside a span, like a cache hit.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    /// When the event happened, in nanoseconds since the Unix epoch.
    pub time_unix_nano: u64,
    /// A short description, like `Cache hit - user:42`.
    pub name: Cow<'static, str>,
    /// Extra details about the event.
    pub attributes: Vec<KeyValue>,
    /// How many attributes were left out because of limits.
    pub dropped_attributes_count: u32,
}

impl Event {
    /// Creates an event with no dropped attributes.
    pub fn new<N: Into<Cow<'static, str>>>(
        time_unix_nano: u64,
        name: N,
        attributes: Vec<KeyValue>,
    ) -> Self {
        Self {
            time_unix_nano,
            name: name.into(),
            attributes,
            dropped_attributes_count: 0,
        }
    }
}

/// A reference from one span to another span, often in another trace, like from a
/// queued job to the request that queued it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    /// The trace of the span this link points to.
    pub trace_id: TraceId,
    /// The span this link points to.
    pub span_id: SpanId,
    /// The W3C `tracestate` of the linked span. Usually empty.
    pub trace_state: String,
    /// Extra details about the link.
    pub attributes: Vec<KeyValue>,
    /// How many attributes were left out because of limits.
    pub dropped_attributes_count: u32,
    /// W3C trace flags of the linked span.
    pub flags: u32,
}

/// One timed operation in a trace, like handling a request or running a query.
#[expect(
    clippy::struct_field_names,
    reason = "field names mirror the OTLP proto"
)]
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Span {
    /// The trace this span belongs to.
    pub trace_id: TraceId,
    /// The id of this span.
    pub span_id: SpanId,
    /// The W3C `tracestate` from an incoming request. Usually empty.
    pub trace_state: String,
    /// The span that this span is part of. `None` for the first span of a trace.
    /// Written as `null`, because Flare requires the field.
    pub parent_span_id: Option<SpanId>,
    /// W3C trace flags in bits 0 to 7, where `1` means the trace is sampled.
    /// Bit 9 says that the parent span is in another process. Bit 8 says that bit
    /// 9 has a value. Without bit 8, a receiver reads bit 9 as unknown.
    pub flags: u32,
    /// A short description, like `GET /users/{id}`.
    pub name: Cow<'static, str>,
    /// What role the span plays.
    pub kind: SpanKind,
    /// When the operation started, in nanoseconds since the Unix epoch.
    pub start_time_unix_nano: u64,
    /// When the operation ended, in nanoseconds since the Unix epoch.
    pub end_time_unix_nano: u64,
    /// Extra details about the operation, like `http.request.method`.
    pub attributes: Vec<KeyValue>,
    /// How many attributes were left out because of limits.
    pub dropped_attributes_count: u32,
    /// Things that happened during the operation.
    pub events: Vec<Event>,
    /// How many events were left out because of limits.
    pub dropped_events_count: u32,
    /// References to other spans, often in other traces.
    pub links: Vec<Link>,
    /// How many links were left out because of limits.
    pub dropped_links_count: u32,
    /// Whether the operation succeeded.
    pub status: Status,
    /// The library that recorded the span, like `laravel`. `None` for a span that
    /// the Flare client recorded itself. The encoders write the scope on the
    /// `scopeSpans` entry of the span, not on the span.
    #[serde(skip)]
    pub scope: Option<InstrumentationScope>,
}

impl Span {
    /// Creates a span without a parent, attributes, events, links or scope, and
    /// with an unset status. The start and end times are 0.
    ///
    /// # Examples
    ///
    /// Set the other fields with struct update syntax:
    ///
    /// ```
    /// use flareapp_otlp::{Span, SpanId, SpanKind, TraceId, now_unix_nanos};
    ///
    /// let span = Span {
    ///     start_time_unix_nano: now_unix_nanos(),
    ///     ..Span::new(TraceId::random(), SpanId::random(), "checkout", SpanKind::Internal)
    /// };
    /// ```
    pub fn new<N: Into<Cow<'static, str>>>(
        trace_id: TraceId,
        span_id: SpanId,
        name: N,
        kind: SpanKind,
    ) -> Self {
        Self {
            trace_id,
            span_id,
            trace_state: String::new(),
            parent_span_id: None,
            flags: 0,
            name: name.into(),
            kind,
            start_time_unix_nano: 0,
            end_time_unix_nano: 0,
            attributes: Vec::new(),
            dropped_attributes_count: 0,
            events: Vec::new(),
            dropped_events_count: 0,
            links: Vec::new(),
            dropped_links_count: 0,
            status: Status::default(),
            scope: None,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportTraceServiceRequest<'a> {
    resource_spans: [ResourceSpans<'a>; 1],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ResourceSpans<'a> {
    resource: &'a Resource,
    scope_spans: Vec<ScopeSpans<'a>>,
}

/// The spans of one request that share an instrumentation scope: one `scopeSpans`
/// entry.
#[derive(Serialize)]
pub(crate) struct ScopeSpans<'a> {
    /// The scope as the spans have it, to find the entry of a span.
    #[serde(skip)]
    key: Option<&'a InstrumentationScope>,
    pub(crate) scope: Cow<'a, InstrumentationScope>,
    pub(crate) spans: Vec<&'a Span>,
}

/// Groups spans by their scope, in the order the scopes first appear. A span
/// without a scope goes in the entry of `default`, the scope of the Flare client.
///
/// A scope without a version gets the version of `default`, because Flare
/// requires a scope version.
pub(crate) fn by_scope<'a, I>(default: &'a InstrumentationScope, spans: I) -> Vec<ScopeSpans<'a>>
where
    I: IntoIterator<Item = &'a Span>,
{
    let mut groups: Vec<ScopeSpans<'a>> = Vec::new();

    for span in spans {
        let key = span.scope.as_ref();

        match groups.iter_mut().find(|group| group.key == key) {
            Some(group) => group.spans.push(span),
            None => groups.push(ScopeSpans {
                key,
                scope: sent_scope(default, key),
                spans: vec![span],
            }),
        }
    }

    groups
}

/// Returns the scope to send for the spans with the scope `scope`.
fn sent_scope<'a>(
    default: &'a InstrumentationScope,
    scope: Option<&'a InstrumentationScope>,
) -> Cow<'a, InstrumentationScope> {
    match scope {
        None => Cow::Borrowed(default),
        Some(scope) if scope.version.is_empty() => Cow::Owned(InstrumentationScope {
            version: default.version.clone(),
            ..scope.clone()
        }),
        Some(scope) => Cow::Borrowed(scope),
    }
}

/// Encodes spans as the JSON body for `/v1/traces`. All spans share one resource.
/// The spans of each scope become one `scopeSpans` entry, and a span without a
/// scope goes in the entry of `scope`, the scope of the Flare client. A scope
/// without a version gets the version of `scope`, because Flare requires one.
///
/// # Errors
///
/// Returns an error when the spans cannot be turned into JSON. With these types,
/// this does not happen in practice.
pub fn encode_traces_json<'a, I>(
    resource: &Resource,
    scope: &'a InstrumentationScope,
    spans: I,
) -> serde_json::Result<Vec<u8>>
where
    I: IntoIterator<Item = &'a Span>,
{
    serde_json::to_vec(&ExportTraceServiceRequest {
        resource_spans: [ResourceSpans {
            resource,
            scope_spans: by_scope(scope, spans),
        }],
    })
}
