//! Finds the spans that start a piece of work, and the entry point they describe.
//!
//! [`EntryFields`] in `flareapp-core` holds the rules that decide the entry point
//! of a span. This module reads the `tracing` fields into [`EntryFields`]. The
//! layer stores the entry point on the span as a [`SpanEntryPoint`], where logs,
//! reports and the root span of the trace find the entry point.

use std::fmt;

use tracing::Subscriber;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Record};
use tracing_subscriber::registry::{ExtensionsMut, LookupSpan, SpanRef};

use flareapp_core::{EntryFields, EntryPoint, SpanEntryPoint};

/// Reads the fields of a new span. Returns `None` when the span has no
/// `otel.kind` or `flare.span_type` field, so the span cannot have an entry
/// point. That check reads no values, so other spans cost almost nothing.
pub(crate) fn read_entry_fields(attributes: &Attributes<'_>) -> Option<EntryFields> {
    let metadata = attributes.metadata();
    let field_set = metadata.fields();
    if field_set.field("otel.kind").is_none() && field_set.field("flare.span_type").is_none() {
        return None;
    }

    let mut fields = EntryFields::new(metadata.name());
    attributes.record(&mut EntryVisitor(&mut fields));

    Some(fields)
}

/// Records the values of `tracing` fields into [`EntryFields`].
///
/// [`EntryFields`] lives in `flareapp-core`, and `Visit` lives in `tracing`, so
/// this crate cannot implement `Visit` for [`EntryFields`] itself.
struct EntryVisitor<'a>(&'a mut EntryFields);

impl Visit for EntryVisitor<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.set(field.name(), || value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.0.set(field.name(), || format!("{value:?}"));
    }
}

/// Returns the entry point of `span`, or of its closest parent that has one.
pub(crate) fn closest_entry_point<S>(span: &SpanRef<'_, S>) -> Option<EntryPoint>
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    span.scope().find_map(|span| own_entry_point(&span))
}

/// Returns the entry point of `span` itself, without its parents.
fn own_entry_point<S>(span: &SpanRef<'_, S>) -> Option<EntryPoint>
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    span.extensions()
        .get::<SpanEntryPoint>()
        .map(|entry_point| entry_point.0.clone())
}

/// Stores the fields of a new span and the entry point they describe.
pub(crate) fn store<S>(span: &SpanRef<'_, S>, fields: EntryFields)
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    let entry_point = fields.entry_point();
    let mut extensions = span.extensions_mut();
    extensions.replace(fields);
    set_entry_point(&mut extensions, entry_point);
}

/// Adds fields that were recorded after the span was created, and updates the
/// entry point of the span. Does nothing for a span that cannot have an entry
/// point, and for values that change no entry field.
pub(crate) fn record<S>(span: &SpanRef<'_, S>, values: &Record<'_>)
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    if span.extensions().get::<EntryFields>().is_none() {
        return;
    }

    // Read the values into a new `EntryFields` before locking the span. Formatting
    // a value runs app code, and that code can lock the span too.
    let mut recorded = EntryFields::default();
    values.record(&mut EntryVisitor(&mut recorded));
    merge(span, recorded);
}

/// Copies the fields that `added` has set over the stored fields of `span`, and
/// updates the entry point of the span. Does nothing for a span that cannot have
/// an entry point, and for an `added` without fields.
pub(crate) fn merge<S>(span: &SpanRef<'_, S>, added: EntryFields)
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    if added.is_empty() {
        return;
    }

    let mut extensions = span.extensions_mut();
    let Some(fields) = extensions.get_mut::<EntryFields>() else {
        return;
    };
    fields.merge(added);
    let entry_point = fields.entry_point();
    set_entry_point(&mut extensions, entry_point);
}

/// Copies the fields that `added` has set over the stored fields of `span`, like
/// [`merge`]. A span without stored fields gets new fields with the name of the
/// span and the fields of `added`.
pub(crate) fn merge_or_store<S>(span: &SpanRef<'_, S>, added: EntryFields)
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    if span.extensions().get::<EntryFields>().is_some() {
        merge(span, added);
    } else if !added.is_empty() {
        let mut fields = EntryFields::new(span.name());
        fields.merge(added);
        store(span, fields);
    }
}

/// Replaces the stored entry point of a span, or removes it when there is none.
fn set_entry_point(extensions: &mut ExtensionsMut<'_>, entry_point: Option<EntryPoint>) {
    match entry_point {
        Some(entry_point) => {
            extensions.replace(SpanEntryPoint(entry_point));
        }
        None => {
            extensions.remove::<SpanEntryPoint>();
        }
    }
}
