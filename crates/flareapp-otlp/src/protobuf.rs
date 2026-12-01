//! Encodes log records and spans as OTLP protobuf, the binary format that
//! OpenTelemetry exporters send by default.
//!
//! The functions copy the types of this crate into the message types of
//! `opentelemetry-proto`, which are generated from the OTLP proto files. `prost`
//! then writes the bytes.

use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1 as common_proto;
use opentelemetry_proto::tonic::common::v1::any_value::Value;
use opentelemetry_proto::tonic::logs::v1 as logs_proto;
use opentelemetry_proto::tonic::resource::v1 as resource_proto;
use opentelemetry_proto::tonic::trace::v1 as trace_proto;
use prost::Message;

use crate::trace::by_scope;
use crate::{
    AnyValue, Event, InstrumentationScope, KeyValue, Link, LogRecord, Resource, ScopeLogs, Span,
    SpanId, TraceId,
};

/// Encodes spans as the protobuf body for `/v1/traces`. All spans share one
/// resource. The spans of each scope become one `scopeSpans` entry, as in
/// [`encode_traces_json`](crate::encode_traces_json).
pub fn encode_traces_protobuf<'a, I>(
    resource: &Resource,
    scope: &'a InstrumentationScope,
    spans: I,
) -> Vec<u8>
where
    I: IntoIterator<Item = &'a Span>,
{
    let scope_spans = by_scope(scope, spans)
        .into_iter()
        .map(|group| trace_proto::ScopeSpans {
            scope: Some(scope_message(&group.scope)),
            spans: group.spans.into_iter().map(span_message).collect(),
            schema_url: String::new(),
        })
        .collect();

    ExportTraceServiceRequest {
        resource_spans: vec![trace_proto::ResourceSpans {
            resource: Some(resource_message(resource)),
            scope_spans,
            schema_url: String::new(),
        }],
    }
    .encode_to_vec()
}

/// Encodes log records as the protobuf body for `/v1/logs`. All records share one
/// resource, and each [`ScopeLogs`] becomes one `scopeLogs` entry.
pub fn encode_logs_protobuf(resource: &Resource, scope_logs: &[ScopeLogs<'_>]) -> Vec<u8> {
    ExportLogsServiceRequest {
        resource_logs: vec![logs_proto::ResourceLogs {
            resource: Some(resource_message(resource)),
            scope_logs: scope_logs.iter().map(scope_logs_message).collect(),
            schema_url: String::new(),
        }],
    }
    .encode_to_vec()
}

fn scope_logs_message(scope_logs: &ScopeLogs<'_>) -> logs_proto::ScopeLogs {
    logs_proto::ScopeLogs {
        scope: Some(scope_message(&scope_logs.scope)),
        log_records: scope_logs
            .log_records
            .iter()
            .copied()
            .map(log_record_message)
            .collect(),
        schema_url: String::new(),
    }
}

fn resource_message(resource: &Resource) -> resource_proto::Resource {
    resource_proto::Resource {
        attributes: key_value_messages(&resource.attributes),
        dropped_attributes_count: resource.dropped_attributes_count,
        entity_refs: Vec::new(),
    }
}

fn scope_message(scope: &InstrumentationScope) -> common_proto::InstrumentationScope {
    common_proto::InstrumentationScope {
        name: scope.name.to_string(),
        version: scope.version.to_string(),
        attributes: key_value_messages(&scope.attributes),
        dropped_attributes_count: scope.dropped_attributes_count,
    }
}

fn span_message(span: &Span) -> trace_proto::Span {
    trace_proto::Span {
        trace_id: span.trace_id.to_vec(),
        span_id: span.span_id.to_vec(),
        trace_state: span.trace_state.clone(),
        parent_span_id: span.parent_span_id.map(SpanId::to_vec).unwrap_or_default(),
        flags: span.flags,
        name: span.name.to_string(),
        kind: i32::from(span.kind as u8),
        start_time_unix_nano: span.start_time_unix_nano,
        end_time_unix_nano: span.end_time_unix_nano,
        attributes: key_value_messages(&span.attributes),
        dropped_attributes_count: span.dropped_attributes_count,
        events: span.events.iter().map(event_message).collect(),
        dropped_events_count: span.dropped_events_count,
        links: span.links.iter().map(link_message).collect(),
        dropped_links_count: span.dropped_links_count,
        status: Some(trace_proto::Status {
            message: span.status.message.clone().unwrap_or_default(),
            code: i32::from(span.status.code as u8),
        }),
    }
}

fn event_message(event: &Event) -> trace_proto::span::Event {
    trace_proto::span::Event {
        time_unix_nano: event.time_unix_nano,
        name: event.name.to_string(),
        attributes: key_value_messages(&event.attributes),
        dropped_attributes_count: event.dropped_attributes_count,
    }
}

fn link_message(link: &Link) -> trace_proto::span::Link {
    trace_proto::span::Link {
        trace_id: link.trace_id.to_vec(),
        span_id: link.span_id.to_vec(),
        trace_state: link.trace_state.clone(),
        attributes: key_value_messages(&link.attributes),
        dropped_attributes_count: link.dropped_attributes_count,
        flags: link.flags,
    }
}

fn log_record_message(record: &LogRecord) -> logs_proto::LogRecord {
    logs_proto::LogRecord {
        time_unix_nano: record.time_unix_nano,
        observed_time_unix_nano: record.observed_time_unix_nano,
        severity_number: i32::from(record.severity_number as u8),
        severity_text: record.severity_text.to_string(),
        body: Some(common_proto::AnyValue {
            value: Some(Value::StringValue(record.body.clone())),
        }),
        attributes: key_value_messages(&record.attributes),
        dropped_attributes_count: record.dropped_attributes_count,
        flags: record.flags,
        trace_id: record.trace_id.map(TraceId::to_vec).unwrap_or_default(),
        span_id: record.span_id.map(SpanId::to_vec).unwrap_or_default(),
        event_name: record.event_name.as_deref().unwrap_or_default().to_owned(),
    }
}

fn key_value_messages(attributes: &[KeyValue]) -> Vec<common_proto::KeyValue> {
    attributes
        .iter()
        .map(|attribute| common_proto::KeyValue {
            key: attribute.key.to_string(),
            value: Some(any_value_message(&attribute.value)),
            // Only profiles use this index into a string table. OTLP requires `0`
            // when `key` is set.
            key_strindex: 0,
        })
        .collect()
}

fn any_value_message(value: &AnyValue) -> common_proto::AnyValue {
    let value = match value {
        AnyValue::String(text) => Value::StringValue(text.clone()),
        AnyValue::Bool(flag) => Value::BoolValue(*flag),
        AnyValue::Int(number) => Value::IntValue(*number),
        AnyValue::Double(number) => Value::DoubleValue(*number),
        AnyValue::Array(array) => Value::ArrayValue(common_proto::ArrayValue {
            values: array.values.iter().map(any_value_message).collect(),
        }),
        AnyValue::Kvlist(list) => Value::KvlistValue(common_proto::KeyValueList {
            values: key_value_messages(&list.values),
        }),
    };

    common_proto::AnyValue { value: Some(value) }
}
