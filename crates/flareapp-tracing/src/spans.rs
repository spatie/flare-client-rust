//! What the layer stores on each `tracing` span, and how a closed span becomes an
//! OTLP span.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::mem;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tracing::Subscriber;
use tracing::span::Attributes;
use tracing_subscriber::registry::{LookupSpan, SpanRef};

use flareapp_core::{EntryPoint, LogLine};
use flareapp_otlp::{
    AnyValue, Event, KeyValue, KeyValueList, Span, SpanId, SpanKind, Status, StatusCode, TraceId,
    find_attribute, now_unix_nanos,
};

use crate::exceptions::Exception;
use crate::fields::Fields;
use crate::propagation::RemoteParent;

/// Returns `span`, or its closest parent span that has Flare data.
pub(crate) fn closest_span_with_data<'a, S>(span: &SpanRef<'a, S>) -> Option<SpanRef<'a, S>>
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    span.scope()
        .find(|candidate| candidate.extensions().get::<SpanData>().is_some())
}

/// Returns the closest parent span of `span` that has Flare data. Unlike
/// [`closest_span_with_data`], this skips `span` itself.
pub(crate) fn closest_ancestor_with_data<'a, S>(span: &SpanRef<'a, S>) -> Option<SpanRef<'a, S>>
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    span.scope()
        .skip(1)
        .find(|candidate| candidate.extensions().get::<SpanData>().is_some())
}

/// The most spans a trace keeps, the same as the PHP and JS clients.
const MAX_SPANS_PER_TRACE: usize = 1024;

/// The most attributes a span keeps.
const MAX_ATTRIBUTES: usize = 128;

/// The most events a span keeps.
const MAX_EVENTS: usize = 128;

/// The most `flareapp-sqlx` queries a span remembers, see
/// [`SpanData::expect_query`].
const MAX_EXPECTED_QUERIES: usize = 32;

/// The W3C flag that says the trace is sampled. It is bit 0 of the flags in a
/// `traceparent` header, and of the OTLP span `flags`.
pub(crate) const FLAG_SAMPLED: u32 = 0x01;

/// Bit 8 of the OTLP span `flags`. It says that bit 9 has a value. Without bit 8,
/// a receiver reads bit 9 as unknown.
const FLAG_HAS_IS_REMOTE: u32 = 0x100;

/// Bit 9 of the OTLP span `flags`. It says that the parent span is in another
/// process, like the service that sent an incoming request. Flare reads it to tell
/// the first span of a service apart from a child span.
const FLAG_IS_REMOTE: u32 = 0x200;

/// The finished spans of one trace in this process. They wait here until the
/// local root closes, and then go out together.
#[derive(Debug)]
pub(crate) struct TraceBuffer {
    spans: Mutex<Vec<Span>>,
    /// How many spans of this trace were started, including the root.
    started: AtomicUsize,
}

impl TraceBuffer {
    /// Creates the buffer of a new trace. The root span counts as started.
    fn new() -> Self {
        Self {
            spans: Mutex::new(Vec::new()),
            started: AtomicUsize::new(1),
        }
    }

    /// Counts a new span of this trace. Returns `false` when the trace already
    /// has [`MAX_SPANS_PER_TRACE`] spans, so the new span is not recorded.
    fn start_span(&self) -> bool {
        self.started.fetch_add(1, Ordering::Relaxed) < MAX_SPANS_PER_TRACE
    }

    /// Returns `true` when no span of this trace started after the root.
    fn has_only_root(&self) -> bool {
        self.started.load(Ordering::Relaxed) == 1
    }

    /// Takes out the finished spans, to send them.
    ///
    /// A panic in another thread poisons the lock. The spans inside stay valid,
    /// so the layer keeps using them.
    pub(crate) fn take(&self) -> Vec<Span> {
        mem::take(&mut *self.spans.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn push(&self, span: Span) {
        self.spans
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(span);
    }
}

/// What a child span needs from its parent. The layer copies this value out of
/// the parent, so the parent is not locked while the child records its fields.
#[derive(Debug)]
pub(crate) struct Parent {
    trace_id: TraceId,
    span_id: SpanId,
    sampled: bool,
    /// `true` when the trace had room for the child, see [`TraceBuffer::start_span`].
    has_room: bool,
    trace: Arc<TraceBuffer>,
}

/// What the layer keeps on each span.
#[derive(Debug)]
pub(crate) struct SpanData {
    pub(crate) trace_id: TraceId,
    pub(crate) span_id: SpanId,
    pub(crate) sampled: bool,
    role: Role,
    pub(crate) trace: Arc<TraceBuffer>,
    /// Queries of `flareapp-sqlx` that run inside this span, with the id of their
    /// query span. See [`SpanData::expect_query`].
    expected_queries: VecDeque<(String, SpanId)>,
    /// The details that become the OTLP span. `None` when the span is not sent.
    recording: Option<Recording>,
}

/// The place of a span in its trace, in this process.
#[derive(Debug)]
enum Role {
    /// The first span of the trace in this process. Closing this span sends the
    /// trace.
    LocalRoot {
        /// The span of the incoming request, from its `traceparent` header.
        /// `None` when the trace starts in this process.
        remote_parent: Option<SpanId>,
        /// The entry point of the nested scope that the span last exited from.
        /// The layer keeps it only when the trace is sampled.
        nested_entry_point: Option<EntryPoint>,
    },
    /// A span below the local root, with a parent span in this process.
    Child { parent_span_id: SpanId },
}

impl Role {
    /// Returns the id of the parent span, or `None` for a local root without a
    /// remote parent.
    fn parent_span_id(&self) -> Option<SpanId> {
        match self {
            Self::LocalRoot { remote_parent, .. } => *remote_parent,
            Self::Child { parent_span_id } => Some(*parent_span_id),
        }
    }

    /// Returns `true` when the parent span is in another process.
    fn has_remote_parent(&self) -> bool {
        matches!(
            self,
            Self::LocalRoot {
                remote_parent: Some(_),
                ..
            }
        )
    }
}

/// The OTLP span that is being built, with what the layer needs to finish it.
#[derive(Debug)]
struct Recording {
    span: Span,
    /// `true` when the span set `otel.status_code`. Errors then do not change the
    /// status.
    status_is_explicit: bool,
}

impl SpanData {
    /// Starts a trace. A root span always records its details, so a remote parent
    /// that arrives later can still turn sampling on.
    pub(crate) fn root(attributes: &Attributes<'_>, sample_rate: f64) -> Self {
        let trace = Arc::new(TraceBuffer::new());
        let trace_id = TraceId::random();
        let span_id = SpanId::random();

        Self {
            trace_id,
            span_id,
            sampled: fastrand::f64() < sample_rate,
            role: Role::LocalRoot {
                remote_parent: None,
                nested_entry_point: None,
            },
            trace,
            expected_queries: VecDeque::new(),
            recording: Some(Recording::new(trace_id, span_id, None, attributes)),
        }
    }

    /// Counts a new child span of this span, and returns what the child needs
    /// from this span.
    ///
    /// The count happens while the caller holds the lock of this span.
    /// [`SpanData::set_remote_parent`] also needs the lock of the root span. So
    /// `set_remote_parent` either changes the trace id before a child of the root
    /// copies the trace id, or sees the child and changes nothing.
    pub(crate) fn as_parent(&self) -> Parent {
        Parent {
            trace_id: self.trace_id,
            span_id: self.span_id,
            sampled: self.sampled,
            has_room: self.trace.start_span(),
            trace: Arc::clone(&self.trace),
        }
    }

    /// Starts a child span. The child shares the trace and the sampling decision
    /// of its parent.
    pub(crate) fn child(parent: &Parent, attributes: &Attributes<'_>) -> Self {
        let records = parent.sampled && parent.has_room;
        let span_id = SpanId::random();

        Self {
            trace_id: parent.trace_id,
            span_id,
            sampled: parent.sampled,
            role: Role::Child {
                parent_span_id: parent.span_id,
            },
            trace: Arc::clone(&parent.trace),
            expected_queries: VecDeque::new(),
            recording: records.then(|| {
                Recording::new(parent.trace_id, span_id, Some(parent.span_id), attributes)
            }),
        }
    }

    /// Returns `true` when the span is the first span of its trace in this process.
    fn is_local_root(&self) -> bool {
        matches!(self.role, Role::LocalRoot { .. })
    }

    /// Returns `true` when closing this span sends the trace: the span is the
    /// local root, and the trace is sampled.
    pub(crate) fn sends_trace(&self) -> bool {
        self.sampled && self.is_local_root()
    }

    /// Keeps the entry point of the nested scope that the span exits from. The
    /// nested scope of a request usually ends before the root span closes, so
    /// the layer reads the entry point back with
    /// [`SpanData::take_nested_entry_point`]. Does nothing on a child span.
    ///
    /// An instrumented future exits its span after each poll, so this function
    /// clones the entry point only when it differs from the kept one.
    pub(crate) fn set_nested_entry_point(&mut self, entry_point: &EntryPoint) {
        if let Role::LocalRoot {
            nested_entry_point, ..
        } = &mut self.role
            && nested_entry_point.as_ref() != Some(entry_point)
        {
            *nested_entry_point = Some(entry_point.clone());
        }
    }

    /// Takes out the entry point that [`SpanData::set_nested_entry_point`] kept.
    pub(crate) fn take_nested_entry_point(&mut self) -> Option<EntryPoint> {
        match &mut self.role {
            Role::LocalRoot {
                nested_entry_point, ..
            } => nested_entry_point.take(),
            Role::Child { .. } => None,
        }
    }

    /// Returns `true` when the layer keeps the details of this span. Only these
    /// spans can be sent.
    pub(crate) fn is_recording(&self) -> bool {
        self.recording.is_some()
    }

    /// Adds fields that were recorded after the span was created.
    pub(crate) fn record(&mut self, fields: Vec<KeyValue>) {
        if let Some(recording) = &mut self.recording {
            recording.add_fields(fields);
        }
    }

    /// Sets an attribute, or replaces it when the span already has one with that
    /// key.
    pub(crate) fn set_attribute(&mut self, attribute: KeyValue) {
        if let Some(recording) = &mut self.recording {
            recording.set_attribute(attribute.key, attribute.value);
        }
    }

    /// Returns the recording of a sampled span. A root span records also when it
    /// is not sampled, see [`SpanData::root`], so span events check `sampled`
    /// first.
    fn sampled_recording(&mut self) -> Option<&mut Recording> {
        if !self.sampled {
            return None;
        }

        self.recording.as_mut()
    }

    /// Adds a log line as a `log` span event.
    pub(crate) fn add_log_event(&mut self, line: &LogLine) {
        let Some(recording) = self.sampled_recording() else {
            return;
        };

        recording.add_event(
            "Log entry",
            vec![
                KeyValue::new("flare.span_event_type", "log"),
                KeyValue::new("log.message", line.message.clone()),
                KeyValue::new("log.level", line.level().as_str()),
                KeyValue::new(
                    "log.context",
                    AnyValue::Kvlist(KeyValueList {
                        values: line.fields.clone(),
                    }),
                ),
            ],
        );
    }

    /// Adds a report as an `exception` span event. An unhandled report, like a
    /// panic, also marks the span as failed.
    pub(crate) fn add_exception(&mut self, exception: &Exception) {
        let Some(recording) = self.sampled_recording() else {
            return;
        };

        recording.add_exception_event(
            &exception.class,
            &exception.message,
            vec![
                KeyValue::new("exception.handled", exception.handled),
                KeyValue::new("exception.id", exception.id.clone()),
            ],
        );

        if !exception.handled {
            recording.mark_error(&exception.message);
        }
    }

    /// Adds an error that the span's code caught, like a failed database query,
    /// as an `exception` span event, and marks the span as failed.
    pub(crate) fn add_error(&mut self, exception_type: &str, message: &str) {
        let Some(recording) = self.sampled_recording() else {
            return;
        };

        recording.add_exception_event(exception_type, message, Vec::new());
        recording.mark_error(message);
    }

    /// Remembers that a `flareapp-sqlx` query span with the id `span_id` runs
    /// `sql` inside this span. When the sqlx event for that query arrives, the
    /// layer does not create a second span.
    ///
    /// The list keeps the last [`MAX_EXPECTED_QUERIES`] queries. Without a limit,
    /// the list grows forever when the app turns sqlx events off, because no event
    /// takes the entries out.
    pub(crate) fn expect_query(&mut self, sql: String, span_id: SpanId) {
        if self.expected_queries.len() >= MAX_EXPECTED_QUERIES {
            self.expected_queries.pop_front();
        }
        self.expected_queries.push_back((sql, span_id));
    }

    /// Takes out a query that [`SpanData::expect_query`] remembered, and returns
    /// the id of its query span.
    pub(crate) fn take_expected_query(&mut self, sql: &str) -> Option<SpanId> {
        let index = self
            .expected_queries
            .iter()
            .position(|(expected, _)| expected == sql)?;

        self.expected_queries
            .remove(index)
            .map(|(_, span_id)| span_id)
    }

    /// Returns `true` when the span describes a database call, because it has
    /// `db.system.name`.
    pub(crate) fn is_database_span(&self) -> bool {
        self.recording
            .as_ref()
            .is_some_and(|recording| recording.has_attribute("db.system.name"))
    }

    /// Marks the span as failed, for example after an `error!` event.
    pub(crate) fn mark_error(&mut self, message: &str) {
        if let Some(recording) = &mut self.recording {
            recording.mark_error(message);
        }
    }

    /// Makes the span of an incoming request the parent of this root span. The
    /// sampling decision of the remote service replaces the decision of this span.
    ///
    /// Returns `false` and changes nothing when this span is not a local root, or
    /// when it already has children.
    pub(crate) fn set_remote_parent(&mut self, parent: &RemoteParent) -> bool {
        let Role::LocalRoot { remote_parent, .. } = &mut self.role else {
            return false;
        };
        if !self.trace.has_only_root() {
            return false;
        }

        *remote_parent = Some(parent.span_id);
        self.trace_id = parent.trace_id;
        self.sampled = parent.sampled;

        true
    }

    /// Turns the closed span into an OTLP span and puts it in the buffer of the
    /// trace. Does nothing when the span is not sent.
    ///
    /// `entry_point` becomes attributes of the span. Pass it only for a span that
    /// sends the trace, see [`SpanData::sends_trace`].
    pub(crate) fn finish(&mut self, entry_point: Option<&EntryPoint>) {
        if !self.sampled {
            return;
        }
        let Some(recording) = self.recording.take() else {
            return;
        };

        let mut span = recording.into_span(self.is_local_root(), entry_point);
        // A remote parent can change these after the span started.
        span.trace_id = self.trace_id;
        span.parent_span_id = self.role.parent_span_id();
        span.flags = flags(self.role.has_remote_parent());
        span.end_time_unix_nano = now_unix_nanos();

        self.trace.push(span);
    }

    /// Adds a span that ended before the layer heard of it, like a sqlx query, as
    /// a child of this span. `span` must already have the trace id of this span,
    /// and this span as its parent.
    ///
    /// When this span is not sampled, the layer drops `span` and does not count
    /// it as a child. A remote parent can then still continue the trace, see
    /// [`SpanData::set_remote_parent`].
    pub(crate) fn add_finished_child(&self, span: Span) {
        if !self.sampled || !self.trace.start_span() {
            return;
        }

        let recording = Recording {
            span,
            status_is_explicit: false,
        };
        let mut span = recording.into_span(false, None);
        span.flags = flags(false);

        self.trace.push(span);
    }
}

/// Returns the OTLP span `flags` of a sampled span.
fn flags(parent_is_remote: bool) -> u32 {
    let flags = FLAG_SAMPLED | FLAG_HAS_IS_REMOTE;

    if parent_is_remote {
        flags | FLAG_IS_REMOTE
    } else {
        flags
    }
}

impl Recording {
    /// Adds the span type, and the entry point on a local root, and returns the
    /// OTLP span.
    fn into_span(mut self, is_local_root: bool, entry_point: Option<&EntryPoint>) -> Span {
        // A `flare.span_type` field wins over the mapped type.
        if !self.has_attribute("flare.span_type")
            && let Some(span_type) = self.mapped_span_type(is_local_root)
        {
            self.set_attribute("flare.span_type", span_type);
        }
        if let Some(entry_point) = entry_point {
            self.add_entry_point(entry_point);
        }
        // Flare groups commands by `process.command`. The PHP client sends the name
        // of the Artisan command there, so the layer sends the span name, like
        // `import`.
        if self.string_attribute("flare.span_type") == Some("command")
            && !self.has_attribute("process.command")
        {
            self.set_attribute("process.command", self.span.name.to_string());
        }
        // OpenTelemetry allows a status description only with an error status.
        if self.span.status.code != StatusCode::Error {
            self.span.status.message = None;
        }

        self.span
    }

    fn new(
        trace_id: TraceId,
        span_id: SpanId,
        parent_span_id: Option<SpanId>,
        attributes: &Attributes<'_>,
    ) -> Self {
        let metadata = attributes.metadata();
        let mut recording = Self {
            span: Span {
                parent_span_id,
                start_time_unix_nano: now_unix_nanos(),
                ..Span::new(trace_id, span_id, metadata.name(), SpanKind::Internal)
            },
            status_is_explicit: false,
        };

        let mut fields = Fields::default();
        attributes.record(&mut fields);
        recording.add_fields(fields.values);

        // The same names as `tracing-opentelemetry`. Flare reads them to show where
        // a span comes from, and to type child spans as functions.
        recording.set_attribute("target", metadata.target().to_owned());
        if let Some(module) = metadata.module_path() {
            recording.set_attribute("code.module.name", module.to_owned());
        }
        if let Some(file) = metadata.file() {
            recording.set_attribute("code.file.path", file.to_owned());
        }
        if let Some(line) = metadata.line() {
            recording.set_attribute("code.line.number", i64::from(line));
        }

        recording
    }

    /// Adds fields as attributes. The special `otel.*` fields of
    /// `tracing-opentelemetry` set the name, kind and status instead.
    fn add_fields(&mut self, fields: Vec<KeyValue>) {
        for field in fields {
            match (field.key.as_ref(), field.value.as_str()) {
                ("otel.name", Some(name)) => self.span.name = Cow::Owned(name.to_owned()),
                ("otel.kind", Some(kind)) => {
                    self.span.kind = parse_kind(kind).unwrap_or(self.span.kind);
                }
                ("otel.status_code", Some(code)) => {
                    if let Some(code) = parse_status_code(code) {
                        self.span.status.code = code;
                        self.status_is_explicit = true;
                    }
                }
                ("otel.status_description", Some(message)) => {
                    self.span.status.message = Some(message.to_owned());
                }
                _ => self.set_attribute(field.key, field.value),
            }
        }
    }

    /// Sets an attribute, or replaces it when the span already has one with that
    /// key. Above the limit, new attributes are dropped and counted.
    fn set_attribute<K: Into<Cow<'static, str>>, V: Into<AnyValue>>(&mut self, key: K, value: V) {
        let attribute = KeyValue::new(key, value);

        if let Some(existing) = self
            .span
            .attributes
            .iter_mut()
            .find(|existing| existing.key == attribute.key)
        {
            existing.value = attribute.value;
        } else if self.span.attributes.len() < MAX_ATTRIBUTES {
            self.span.attributes.push(attribute);
        } else {
            self.span.dropped_attributes_count += 1;
        }
    }

    fn add_event<N: Into<Cow<'static, str>>>(&mut self, name: N, attributes: Vec<KeyValue>) {
        if self.span.events.len() >= MAX_EVENTS {
            self.span.dropped_events_count += 1;
            return;
        }

        self.span
            .events
            .push(Event::new(now_unix_nanos(), name, attributes));
    }

    /// Adds an `exception` span event with the type and the message of an error.
    /// `extra` attributes come after those two.
    fn add_exception_event(&mut self, exception_type: &str, message: &str, extra: Vec<KeyValue>) {
        let mut attributes = vec![
            KeyValue::new("flare.span_event_type", "exception"),
            KeyValue::new("exception.type", exception_type.to_owned()),
            KeyValue::new("exception.message", message.to_owned()),
        ];
        attributes.extend(extra);

        self.add_event(format!("Exception - {exception_type}"), attributes);
    }

    fn mark_error(&mut self, message: &str) {
        if self.status_is_explicit || self.span.status.code == StatusCode::Error {
            return;
        }

        self.span.status = Status {
            message: Some(message.to_owned()),
            code: StatusCode::Error,
        };
    }

    fn has_attribute(&self, key: &str) -> bool {
        find_attribute(&self.span.attributes, key).is_some()
    }

    /// Returns the value of a string attribute.
    fn string_attribute(&self, key: &str) -> Option<&str> {
        find_attribute(&self.span.attributes, key)?.as_str()
    }

    /// Picks the Flare span type from the span's kind and attributes.
    ///
    /// The types are Flare's generic types, and the rules follow the order Flare
    /// uses for spans without a type. An `internal` root span becomes an
    /// `operation`, which Flare lists under Operations. Other spans that match
    /// nothing get no type, and Flare picks one itself: for example a job for a
    /// root span of kind `consumer`.
    fn mapped_span_type(&self, is_local_root: bool) -> Option<&'static str> {
        let kind = self.span.kind;
        let has_method = self.has_attribute("http.request.method");

        if self.has_attribute("db.system.name")
            || self.has_attribute("db.query.text")
            || self.has_attribute("db.statement")
        {
            Some("query")
        } else if kind == SpanKind::Server && has_method {
            Some("request")
        } else if kind == SpanKind::Client && has_method {
            Some("http_client")
        } else if is_local_root && kind == SpanKind::Internal {
            Some("operation")
        } else {
            None
        }
    }

    /// Adds the entry point to the root span of a trace. Entry point fields that
    /// the span set itself win.
    fn add_entry_point(&mut self, entry_point: &EntryPoint) {
        for (key, value) in entry_point.attributes() {
            if !self.has_attribute(key) {
                self.set_attribute(key, value);
            }
        }
    }
}

/// Parses an `otel.kind` value in any case, like `server` or `Consumer`.
pub(crate) fn parse_kind(kind: &str) -> Option<SpanKind> {
    const KINDS: [(&str, SpanKind); 5] = [
        ("internal", SpanKind::Internal),
        ("server", SpanKind::Server),
        ("client", SpanKind::Client),
        ("producer", SpanKind::Producer),
        ("consumer", SpanKind::Consumer),
    ];

    KINDS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(kind))
        .map(|&(_, span_kind)| span_kind)
}

/// Parses an `otel.status_code` value in any case, like `error` or `Ok`.
fn parse_status_code(code: &str) -> Option<StatusCode> {
    const CODES: [(&str, StatusCode); 3] = [
        ("unset", StatusCode::Unset),
        ("ok", StatusCode::Ok),
        ("error", StatusCode::Error),
    ];

    CODES
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(code))
        .map(|&(_, status_code)| status_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recording() -> Recording {
        Recording {
            span: Span::new(
                TraceId::random(),
                SpanId::random(),
                "checkout",
                SpanKind::Internal,
            ),
            status_is_explicit: false,
        }
    }

    fn root() -> SpanData {
        SpanData {
            trace_id: TraceId::random(),
            span_id: SpanId::random(),
            sampled: true,
            role: Role::LocalRoot {
                remote_parent: None,
                nested_entry_point: None,
            },
            trace: Arc::new(TraceBuffer::new()),
            expected_queries: VecDeque::new(),
            recording: Some(recording()),
        }
    }

    /// A new child copies the trace id of the root in `as_parent`. A remote
    /// parent that arrives after that must not change the trace id.
    #[test]
    fn a_root_takes_no_remote_parent_after_a_child_copied_its_ids() {
        let mut root = root();
        let _parent = root.as_parent();

        let accepted = root.set_remote_parent(&RemoteParent {
            trace_id: TraceId::random(),
            span_id: SpanId::random(),
            sampled: true,
        });

        assert!(!accepted);
    }

    #[test]
    fn the_root_counts_toward_the_span_limit_of_a_trace() {
        let trace = TraceBuffer::new();

        let children = (0..MAX_SPANS_PER_TRACE + 10)
            .filter(|_| trace.start_span())
            .count();

        assert_eq!(children, MAX_SPANS_PER_TRACE - 1);
    }

    #[test]
    fn parses_otel_kinds_in_any_case() {
        assert_eq!(parse_kind("server"), Some(SpanKind::Server));
        assert_eq!(parse_kind("CLIENT"), Some(SpanKind::Client));
    }

    #[test]
    fn ignores_unknown_otel_kinds() {
        assert_eq!(parse_kind("sideways"), None);
    }

    #[test]
    fn parses_otel_status_codes_in_any_case() {
        assert_eq!(parse_status_code("Error"), Some(StatusCode::Error));
        assert_eq!(parse_status_code("ok"), Some(StatusCode::Ok));
    }

    #[test]
    fn ignores_unknown_otel_status_codes() {
        assert_eq!(parse_status_code("maybe"), None);
    }

    #[test]
    fn counts_the_attributes_above_the_limit() {
        let mut recording = recording();

        for index in 0..MAX_ATTRIBUTES + 2 {
            recording.set_attribute(format!("field_{index}"), 1_i64);
        }

        assert_eq!(
            (
                recording.span.attributes.len(),
                recording.span.dropped_attributes_count
            ),
            (MAX_ATTRIBUTES, 2)
        );
    }

    #[test]
    fn replacing_an_attribute_keeps_room_for_others() {
        let mut recording = recording();

        recording.set_attribute("status", 200_i64);
        recording.set_attribute("status", 500_i64);

        assert_eq!(recording.span.attributes.len(), 1);
    }

    #[test]
    fn counts_the_events_above_the_limit() {
        let mut recording = recording();

        for _ in 0..MAX_EVENTS + 2 {
            recording.add_event("Log entry", Vec::new());
        }

        assert_eq!(
            (
                recording.span.events.len(),
                recording.span.dropped_events_count
            ),
            (MAX_EVENTS, 2)
        );
    }
}
