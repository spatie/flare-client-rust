//! Turns a span of the OpenTelemetry SDK into the OTLP span of `flareapp-otlp`,
//! with the Flare attributes.

use std::time::{SystemTime, UNIX_EPOCH};

use opentelemetry::trace::{self as otel, SpanContext};
use opentelemetry::{Array, Value};
use opentelemetry_sdk::trace::SpanData;

use flareapp_core::{
    EntryFields, EntryPoint, MAX_ATTRIBUTES, MAX_EVENTS, clear_status_message_unless_error,
    finish_span, resolve_entry_point, sampled_span_flags,
};
use flareapp_otlp::{
    AnyValue, ArrayValue, Event, InstrumentationScope, KeyValue, Link, Span, SpanId, SpanKind,
    Status, StatusCode, TraceId,
};

/// Returns `true` when `data` is the first span of its trace in this process: the
/// span has no parent, or the parent is in another process.
/// [`flareapp_core::is_local_root`] has the same check on the OTLP span, after
/// this crate sets the flags.
pub(crate) fn is_local_root(data: &SpanData) -> bool {
    data.parent_span_id == otel::SpanId::INVALID || data.parent_span_is_remote
}

/// Converts a sampled span that ended into an OTLP span, runs `enrich` on the
/// span, and adds the Flare attributes with [`finish`].
///
/// `enrich` is the callback of [`crate::FlareSpanProcessor::enrich_spans`]. The
/// callback can change the span, and returns extra spans. The span keeps its
/// instrumentation scope, so Flare knows which library recorded the span.
/// `mapped_by_flare` names the scopes whose spans get no Flare attributes, as
/// [`crate::FlareSpanProcessor::scopes_mapped_by_flare`] sets them.
///
/// Returns the span, and the extra spans that `enrich` returned. The extra spans
/// get the trace and the flags of the span, and the Flare attributes too. An
/// extra span without a scope goes out under the scope of the Flare client. A
/// local root also gets the entry point of the trace. Call this function on the
/// thread that ended the span, because the entry point can come from the Flare
/// scope of that thread.
pub(crate) fn span(
    data: SpanData,
    enrich: Option<fn(&mut Span) -> Vec<Span>>,
    mapped_by_flare: &[String],
) -> (Span, Vec<Span>) {
    let is_local_root = is_local_root(&data);
    let SpanData {
        span_context,
        parent_span_id,
        parent_span_is_remote,
        span_kind,
        name,
        start_time,
        end_time,
        attributes,
        dropped_attributes_count,
        events,
        links,
        status,
        instrumentation_scope,
    } = data;

    let mut span = Span {
        trace_state: span_context.trace_state().header(),
        parent_span_id: (parent_span_id != otel::SpanId::INVALID).then(|| span_id(parent_span_id)),
        flags: sampled_span_flags(parent_span_is_remote),
        start_time_unix_nano: unix_nanos(start_time),
        end_time_unix_nano: unix_nanos(end_time),
        attributes: attributes.into_iter().map(key_value).collect(),
        dropped_attributes_count,
        events: events.events.into_iter().map(event).collect(),
        dropped_events_count: events.dropped_count,
        links: links.links.into_iter().map(link).collect(),
        dropped_links_count: links.dropped_count,
        status: span_status(status),
        scope: Some(scope(&instrumentation_scope)),
        ..Span::new(
            trace_id(span_context.trace_id()),
            span_id(span_context.span_id()),
            name,
            span_kind_of(&span_kind),
        )
    };

    // An app can raise the limits of the SDK above the limits of Flare.
    span.dropped_attributes_count += truncate(&mut span.attributes, MAX_ATTRIBUTES);
    span.dropped_events_count += truncate(&mut span.events, MAX_EVENTS);

    let mut extra = enrich.map(|enrich| enrich(&mut span)).unwrap_or_default();
    finish(&mut span, is_local_root, mapped_by_flare);

    for child in &mut extra {
        child.trace_id = span.trace_id;
        child.parent_span_id.get_or_insert(span.span_id);
        child.flags = sampled_span_flags(false);
        finish(child, false, mapped_by_flare);
    }

    (span, extra)
}

/// Adds the Flare attributes to a span with [`finish_span`]. A local root also
/// gets the entry point of the trace.
///
/// A span of a scope in `mapped_by_flare` gets no Flare attributes, because Flare
/// maps the spans of that scope itself. That span only loses a status message
/// that OpenTelemetry does not allow.
fn finish(span: &mut Span, is_local_root: bool, mapped_by_flare: &[String]) {
    let is_mapped_by_flare = span
        .scope
        .as_ref()
        .is_some_and(|scope| mapped_by_flare.iter().any(|name| *name == scope.name));
    if is_mapped_by_flare {
        clear_status_message_unless_error(span);
        return;
    }

    let entry_point = is_local_root.then(|| entry_point(span));
    finish_span(span, is_local_root, entry_point.as_ref());
}

/// Returns the entry point of a local root: the entry point of a nested Flare
/// scope, of the span itself, of the app-wide scope, or else of the process. See
/// [`resolve_entry_point`] for the order.
fn entry_point(span: &Span) -> EntryPoint {
    let mut fields = EntryFields::new(span.name.clone());
    fields.set("otel.kind", || kind_name(span.kind).to_owned());
    for attribute in &span.attributes {
        if let Some(value) = attribute.value.as_str() {
            fields.set(&attribute.key, || value.to_owned());
        }
    }

    resolve_entry_point(|| fields.entry_point())
}

/// Converts the instrumentation scope of a span: the library that recorded the
/// span, like `laravel`. A scope without a version gets an empty version.
fn scope(scope: &opentelemetry::InstrumentationScope) -> InstrumentationScope {
    InstrumentationScope {
        attributes: scope.attributes().cloned().map(key_value).collect(),
        ..InstrumentationScope::new(
            scope.name().to_owned(),
            scope.version().unwrap_or_default().to_owned(),
        )
    }
}

/// Keeps the first `max` items of `items`, and returns the number of dropped items.
fn truncate<T>(items: &mut Vec<T>, max: usize) -> u32 {
    let dropped = items.len().saturating_sub(max);
    items.truncate(max);

    u32::try_from(dropped).unwrap_or(u32::MAX)
}

fn trace_id(id: otel::TraceId) -> TraceId {
    TraceId::from_bytes(id.to_bytes())
}

fn span_id(id: otel::SpanId) -> SpanId {
    SpanId::from_bytes(id.to_bytes())
}

/// Returns the time in nanoseconds since the Unix epoch, or `0` for a time
/// before 1970.
fn unix_nanos(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |elapsed| {
        u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
    })
}

fn span_kind_of(kind: &otel::SpanKind) -> SpanKind {
    match kind {
        otel::SpanKind::Client => SpanKind::Client,
        otel::SpanKind::Server => SpanKind::Server,
        otel::SpanKind::Producer => SpanKind::Producer,
        otel::SpanKind::Consumer => SpanKind::Consumer,
        otel::SpanKind::Internal => SpanKind::Internal,
    }
}

/// Returns the name of a span kind in the format of the `otel.kind` field, like
/// `server`.
fn kind_name(kind: SpanKind) -> &'static str {
    match kind {
        SpanKind::Internal => "internal",
        SpanKind::Server => "server",
        SpanKind::Client => "client",
        SpanKind::Producer => "producer",
        SpanKind::Consumer => "consumer",
    }
}

fn span_status(status: otel::Status) -> Status {
    match status {
        otel::Status::Unset => Status::default(),
        otel::Status::Ok => Status {
            message: None,
            code: StatusCode::Ok,
        },
        otel::Status::Error { description } => Status {
            message: (!description.is_empty()).then(|| description.into_owned()),
            code: StatusCode::Error,
        },
    }
}

fn key_value(attribute: opentelemetry::KeyValue) -> KeyValue {
    KeyValue::new(String::from(attribute.key), any_value(attribute.value))
}

fn any_value(value: Value) -> AnyValue {
    match value {
        Value::Bool(value) => AnyValue::Bool(value),
        Value::I64(value) => AnyValue::Int(value),
        Value::F64(value) => AnyValue::Double(value),
        Value::String(value) => AnyValue::String(value.into()),
        Value::Array(array) => AnyValue::Array(ArrayValue {
            values: array_values(array),
        }),
        // A kind of value that a newer OpenTelemetry version adds.
        other => AnyValue::String(other.as_str().into_owned()),
    }
}

fn array_values(array: Array) -> Vec<AnyValue> {
    match array {
        Array::Bool(values) => values.into_iter().map(AnyValue::Bool).collect(),
        Array::I64(values) => values.into_iter().map(AnyValue::Int).collect(),
        Array::F64(values) => values.into_iter().map(AnyValue::Double).collect(),
        Array::String(values) => values
            .into_iter()
            .map(|value| AnyValue::String(value.into()))
            .collect(),
        // A kind of array that a newer OpenTelemetry version adds.
        other => vec![AnyValue::String(other.to_string())],
    }
}

/// Converts a span event. Flare reads the events of `tracing-opentelemetry`
/// itself: an event with a `level` becomes a log entry, and an `exception` event
/// becomes an exception.
fn event(event: otel::Event) -> Event {
    Event {
        dropped_attributes_count: event.dropped_attributes_count,
        ..Event::new(
            unix_nanos(event.timestamp),
            event.name,
            event.attributes.into_iter().map(key_value).collect(),
        )
    }
}

fn link(link: otel::Link) -> Link {
    let context: &SpanContext = &link.span_context;

    Link {
        trace_id: trace_id(context.trace_id()),
        span_id: span_id(context.span_id()),
        trace_state: context.trace_state().header(),
        attributes: link.attributes.into_iter().map(key_value).collect(),
        dropped_attributes_count: link.dropped_attributes_count,
        flags: u32::from(context.trace_flags().to_u8()),
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::time::Duration;

    use opentelemetry::trace::{TraceFlags, TraceState};
    use opentelemetry::{InstrumentationScope as OtelScope, KeyValue as OtelKeyValue};
    use opentelemetry_sdk::trace::{SpanEvents, SpanLinks};

    use flareapp_otlp::find_attribute;

    use super::*;

    const TRACE_ID: [u8; 16] = [7; 16];
    const SPAN_ID: [u8; 8] = [3; 8];

    fn data(name: &'static str, kind: otel::SpanKind, attributes: Vec<OtelKeyValue>) -> SpanData {
        SpanData {
            span_context: SpanContext::new(
                otel::TraceId::from_bytes(TRACE_ID),
                otel::SpanId::from_bytes(SPAN_ID),
                TraceFlags::SAMPLED,
                false,
                TraceState::default(),
            ),
            parent_span_id: otel::SpanId::INVALID,
            parent_span_is_remote: false,
            span_kind: kind,
            name: Cow::Borrowed(name),
            start_time: UNIX_EPOCH + Duration::from_secs(1),
            end_time: UNIX_EPOCH + Duration::from_secs(2),
            attributes,
            dropped_attributes_count: 0,
            events: SpanEvents::default(),
            links: SpanLinks::default(),
            status: otel::Status::Unset,
            instrumentation_scope: OtelScope::builder("laravel").build(),
        }
    }

    fn span_of(data: SpanData) -> Span {
        span(data, None, &[]).0
    }

    /// Converts `data` while Flare maps the spans of the scope `laravel` itself.
    fn mapped_span_of(data: SpanData) -> Span {
        span(data, None, &["laravel".to_owned()]).0
    }

    /// The Flare attributes that a span of a scope that Flare maps does not get.
    const FLARE_ATTRIBUTES: [&str; 4] = [
        "flare.span_type",
        "flare.entry_point.type",
        "flare.entry_point.handler.identifier",
        "process.command",
    ];

    /// Returns the Flare attributes that `span` has, out of [`FLARE_ATTRIBUTES`].
    fn flare_attributes(span: &Span) -> Vec<&'static str> {
        FLARE_ATTRIBUTES
            .into_iter()
            .filter(|key| find_attribute(&span.attributes, key).is_some())
            .collect()
    }

    /// Returns the root span of a web request, recorded under the scope `scope`.
    fn request(scope: &'static str) -> SpanData {
        let mut data = data(
            "GET /users/{id}",
            otel::SpanKind::Server,
            vec![
                OtelKeyValue::new("http.request.method", "GET"),
                OtelKeyValue::new("url.path", "/users/7"),
            ],
        );
        data.instrumentation_scope = OtelScope::builder(scope).build();

        data
    }

    /// Returns the root span of a command, recorded under the scope `scope`. The
    /// span has the span type `command`, so the Flare rules add `process.command`.
    fn command(scope: &'static str) -> SpanData {
        let mut data = data(
            "import",
            otel::SpanKind::Internal,
            vec![OtelKeyValue::new("flare.span_type", "command")],
        );
        data.instrumentation_scope = OtelScope::builder(scope).build();

        data
    }

    #[test]
    fn a_span_of_a_mapped_scope_gets_no_flare_attributes() {
        let span = mapped_span_of(request("laravel"));

        assert_eq!(flare_attributes(&span), Vec::<&str>::new());
    }

    #[test]
    fn a_span_of_another_scope_still_gets_the_flare_attributes() {
        let span = mapped_span_of(request("axum"));

        assert_eq!(
            flare_attributes(&span),
            [
                "flare.span_type",
                "flare.entry_point.type",
                "flare.entry_point.handler.identifier"
            ]
        );
    }

    #[test]
    fn a_command_span_of_a_mapped_scope_gets_no_process_command_or_entry_point() {
        let span = mapped_span_of(command("laravel"));

        assert_eq!(string(&span, "process.command"), None);
        assert_eq!(string(&span, "flare.entry_point.type"), None);
    }

    #[test]
    fn a_command_span_of_another_scope_still_gets_the_process_command() {
        let span = mapped_span_of(command("clap"));

        assert_eq!(string(&span, "process.command").as_deref(), Some("import"));
    }

    #[test]
    fn a_span_of_a_mapped_scope_loses_a_status_message_without_an_error() {
        let enrich: fn(&mut Span) -> Vec<Span> = |span| {
            span.status.message = Some("it went fine".to_owned());

            Vec::new()
        };

        let span = span(
            data("checkout", otel::SpanKind::Internal, Vec::new()),
            Some(enrich),
            &["laravel".to_owned()],
        )
        .0;

        assert_eq!(span.status.message, None);
    }

    #[test]
    fn a_span_of_a_mapped_scope_keeps_the_attribute_limit_of_flare() {
        let attributes = (0..MAX_ATTRIBUTES + 5)
            .map(|index| OtelKeyValue::new(format!("field_{index}"), 1_i64))
            .collect();

        let span = mapped_span_of(data("checkout", otel::SpanKind::Client, attributes));

        assert_eq!(span.attributes.len(), MAX_ATTRIBUTES);
        assert_eq!(span.dropped_attributes_count, 5);
    }

    #[test]
    fn an_extra_span_without_a_scope_still_gets_the_flare_attributes() {
        let enrich: fn(&mut Span) -> Vec<Span> = |_| {
            let mut query = Span::new(
                TraceId::random(),
                SpanId::random(),
                "SELECT users",
                SpanKind::Client,
            );
            query.attributes = vec![KeyValue::new("db.system.name", "sqlite")];

            vec![query]
        };

        let (_, extra) = span(
            data("request", otel::SpanKind::Server, Vec::new()),
            Some(enrich),
            &["laravel".to_owned()],
        );

        assert_eq!(flare_attributes(&extra[0]), ["flare.span_type"]);
    }

    fn string(span: &Span, key: &str) -> Option<String> {
        find_attribute(&span.attributes, key)
            .and_then(AnyValue::as_str)
            .map(str::to_owned)
    }

    #[test]
    fn copies_the_ids_names_and_times() {
        let span = span_of(data("checkout", otel::SpanKind::Internal, Vec::new()));

        assert_eq!(span.trace_id, TraceId::from_bytes(TRACE_ID));
        assert_eq!(span.span_id, SpanId::from_bytes(SPAN_ID));
        assert_eq!(span.parent_span_id, None);
        assert_eq!(span.name, "checkout");
        assert_eq!(span.start_time_unix_nano, 1_000_000_000);
        assert_eq!(span.end_time_unix_nano, 2_000_000_000);
    }

    #[test]
    fn keeps_the_instrumentation_scope() {
        let mut data = data("checkout", otel::SpanKind::Internal, Vec::new());
        data.instrumentation_scope = OtelScope::builder("sqlx")
            .with_version("0.9.0")
            .with_attributes([OtelKeyValue::new("driver", "sqlite")])
            .build();

        let span = span_of(data);

        assert_eq!(
            span.scope,
            Some(InstrumentationScope {
                attributes: vec![KeyValue::new("driver", "sqlite")],
                ..InstrumentationScope::new("sqlx", "0.9.0")
            })
        );
    }

    #[test]
    fn a_scope_without_a_version_has_an_empty_version() {
        let span = span_of(data("checkout", otel::SpanKind::Internal, Vec::new()));

        assert_eq!(span.scope, Some(InstrumentationScope::new("laravel", "")));
    }

    #[test]
    fn a_remote_parent_sets_the_remote_flag() {
        let mut data = data("request", otel::SpanKind::Server, Vec::new());
        data.parent_span_id = otel::SpanId::from_bytes([9; 8]);
        data.parent_span_is_remote = true;

        let span = span_of(data);

        assert_eq!(span.parent_span_id, Some(SpanId::from_bytes([9; 8])));
        assert_eq!(span.flags, sampled_span_flags(true));
    }

    #[test]
    fn a_local_parent_makes_a_child_span() {
        let mut data = data("query", otel::SpanKind::Internal, Vec::new());
        data.parent_span_id = otel::SpanId::from_bytes([9; 8]);

        let span = span_of(data);

        assert_eq!(span.flags, sampled_span_flags(false));
        assert_eq!(string(&span, "flare.span_type"), None);
        assert_eq!(string(&span, "flare.entry_point.type"), None);
    }

    #[test]
    fn a_server_root_is_a_request_with_a_web_entry_point() {
        let span = span_of(data(
            "GET /users/{id}",
            otel::SpanKind::Server,
            vec![
                OtelKeyValue::new("http.request.method", "GET"),
                OtelKeyValue::new("http.route", "/users/{id}"),
                OtelKeyValue::new("url.path", "/users/7"),
            ],
        ));

        assert_eq!(string(&span, "flare.span_type").as_deref(), Some("request"));
        assert_eq!(
            string(&span, "flare.entry_point.type").as_deref(),
            Some("web")
        );
        assert_eq!(
            string(&span, "flare.entry_point.handler.identifier").as_deref(),
            Some("GET /users/{id}")
        );
    }

    #[test]
    fn a_consumer_root_is_a_job_entry_point() {
        let span = span_of(data(
            "send-invoice",
            otel::SpanKind::Consumer,
            vec![OtelKeyValue::new("messaging.destination.name", "billing")],
        ));

        assert_eq!(
            string(&span, "flare.entry_point.type").as_deref(),
            Some("queue")
        );
        assert_eq!(
            string(&span, "flare.entry_point.handler.identifier").as_deref(),
            Some("send-invoice")
        );
    }

    #[test]
    fn an_error_status_keeps_its_message() {
        let mut data = data("checkout", otel::SpanKind::Internal, Vec::new());
        data.status = otel::Status::error("card declined");

        let span = span_of(data);

        assert_eq!(span.status.code, StatusCode::Error);
        assert_eq!(span.status.message.as_deref(), Some("card declined"));
    }

    #[test]
    fn converts_every_kind_of_value() {
        let span = span_of(data(
            "checkout",
            otel::SpanKind::Internal,
            vec![
                OtelKeyValue::new("paid", true),
                OtelKeyValue::new("items", 3_i64),
                OtelKeyValue::new("total", 9.5),
                OtelKeyValue::new(
                    "tags",
                    Value::Array(Array::String(vec!["a".into(), "b".into()])),
                ),
            ],
        ));

        assert_eq!(
            find_attribute(&span.attributes, "paid"),
            Some(&AnyValue::Bool(true))
        );
        assert_eq!(
            find_attribute(&span.attributes, "items"),
            Some(&AnyValue::Int(3))
        );
        assert_eq!(
            find_attribute(&span.attributes, "total"),
            Some(&AnyValue::Double(9.5))
        );
        assert_eq!(
            find_attribute(&span.attributes, "tags"),
            Some(&AnyValue::Array(ArrayValue {
                values: vec![AnyValue::from("a"), AnyValue::from("b")]
            }))
        );
    }

    #[test]
    fn keeps_the_attribute_limit_of_flare() {
        let attributes = (0..MAX_ATTRIBUTES + 5)
            .map(|index| OtelKeyValue::new(format!("field_{index}"), 1_i64))
            .collect();

        // A child span, so the entry point attributes of a root do not count.
        let mut data = data("checkout", otel::SpanKind::Client, attributes);
        data.parent_span_id = otel::SpanId::from_bytes([9; 8]);

        let span = span_of(data);

        assert_eq!(span.attributes.len(), MAX_ATTRIBUTES);
        assert_eq!(span.dropped_attributes_count, 5);
    }
}
