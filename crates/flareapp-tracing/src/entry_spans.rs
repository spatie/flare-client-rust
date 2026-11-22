//! Finds the spans that start a piece of work, and the entry point they describe.
//!
//! A span has an entry point when it follows the OpenTelemetry conventions for
//! one: a `server` span for a web request, or a `consumer` span for a job.
//! OpenTelemetry has no span kind for a command, so a span with
//! `flare.span_type = "command"` is a command. A `server` span with neither
//! `url.full` nor `url.path`, like a gRPC span, is not a web request and has no
//! entry point. The layer stores the entry point on the span as a
//! [`SpanEntryPoint`], where logs, reports and the root span of the trace find it.

use std::fmt;

use tracing::Subscriber;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Record};
use tracing_subscriber::registry::{ExtensionsMut, LookupSpan, SpanRef};

use flareapp_core::{EntryPoint, SpanEntryPoint, WebRequest};
use flareapp_otlp::SpanKind;

use crate::spans::parse_kind;

/// The fields of a span that decide its entry point.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct EntryFields {
    /// The name of the span, like `handle_order_message` for an `#[instrument]`
    /// function.
    name: &'static str,
    /// `otel.name`, which replaces the name of the span.
    otel_name: Option<String>,
    /// `otel.kind`, like `server` or `consumer`.
    kind: Option<String>,
    /// `flare.span_type`, like `command`.
    span_type: Option<String>,
    /// `http.request.method`, like `GET`.
    method: Option<String>,
    /// `http.route`, like `/users/{id}`.
    route: Option<String>,
    /// `url.full`, like `https://shop.test/users/7`.
    url: Option<String>,
    /// `url.path`, like `/users/7`.
    path: Option<String>,
    /// `flare.framework.name`, like `axum`.
    framework: Option<String>,
    /// `messaging.destination.name`, the queue or topic of a job, like `orders`.
    destination: Option<String>,
}

impl EntryFields {
    /// Reads the fields of a new span. Returns `None` when the span has no
    /// `otel.kind` or `flare.span_type` field, so the span cannot have an entry
    /// point.
    /// That check reads no values, so other spans cost almost nothing.
    pub(crate) fn read(attributes: &Attributes<'_>) -> Option<Self> {
        let metadata = attributes.metadata();
        let field_set = metadata.fields();
        if field_set.field("otel.kind").is_none() && field_set.field("flare.span_type").is_none() {
            return None;
        }

        let mut fields = Self {
            name: metadata.name(),
            ..Self::default()
        };
        attributes.record(&mut fields);

        Some(fields)
    }

    /// Returns every field next to the name of the span field it reads. `set` and
    /// `merge` both use this list, so a new field only needs a line here.
    fn slots(&mut self) -> [(&'static str, &mut Option<String>); 9] {
        [
            ("otel.name", &mut self.otel_name),
            ("otel.kind", &mut self.kind),
            ("flare.span_type", &mut self.span_type),
            ("http.request.method", &mut self.method),
            ("http.route", &mut self.route),
            ("url.full", &mut self.url),
            ("url.path", &mut self.path),
            ("flare.framework.name", &mut self.framework),
            ("messaging.destination.name", &mut self.destination),
        ]
    }

    /// Returns `true` when no field was set.
    fn is_empty(&self) -> bool {
        let empty = Self {
            name: self.name,
            ..Self::default()
        };

        *self == empty
    }

    /// Copies the fields that `other` has set over the fields of this value.
    fn merge(&mut self, mut other: Self) {
        for ((_, slot), (_, value)) in self.slots().into_iter().zip(other.slots()) {
            if value.is_some() {
                *slot = value.take();
            }
        }
    }

    /// Returns the entry point of the span, or `None` when the span is not a
    /// command, `server` or `consumer` span.
    pub(crate) fn entry_point(&self) -> Option<EntryPoint> {
        if self.span_type.as_deref() == Some("command") {
            return Some(self.command());
        }

        match parse_kind(self.kind.as_deref()?)? {
            SpanKind::Server => self.web(),
            SpanKind::Consumer => Some(self.queue()),
            _ => None,
        }
    }

    /// Returns a command entry point. Flare lists it under the span name, like
    /// `import`. Its value is the command line of the process.
    fn command(&self) -> EntryPoint {
        EntryPoint::current_process().handler_identifier(self.span_name())
    }

    /// Returns a web entry point. Flare lists it under the method and the route,
    /// like `GET /users/{id}`. Without a route, Flare lists it under the method
    /// and the path, as Flare's protocol does for apps without a router. Returns
    /// `None` when the span has neither `url.full` nor `url.path`, because the
    /// span is not a web request.
    fn web(&self) -> Option<EntryPoint> {
        let url = self.url.as_deref().or(self.path.as_deref())?;

        Some(flareapp_core::web_entry_point(&WebRequest {
            url,
            method: self.method.as_deref(),
            route: self.route.as_deref(),
            path: self.path.as_deref(),
            framework: self.framework.as_deref(),
        }))
    }

    /// Returns a job entry point. Flare lists it under the span name, like
    /// `handle_order_message`. Its value is the queue name from
    /// `messaging.destination.name`, or the span name when the span has no queue
    /// name.
    fn queue(&self) -> EntryPoint {
        let name = self.span_name();
        let queue = self.destination.as_deref().unwrap_or(name);

        EntryPoint::queue(queue).handler_identifier(name)
    }

    /// Returns `otel.name` when the span sets it, and the name of the span
    /// otherwise.
    fn span_name(&self) -> &str {
        self.otel_name.as_deref().unwrap_or(self.name)
    }

    /// Stores the value of `field` when it decides the entry point. `value` only
    /// runs for those fields, so other fields are not formatted.
    fn set<F: FnOnce() -> String>(&mut self, field: &Field, value: F) {
        let name = field.name();
        if let Some((_, slot)) = self.slots().into_iter().find(|(slot, _)| *slot == name) {
            *slot = Some(value());
        }
    }
}

impl Visit for EntryFields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.set(field, || value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.set(field, || format!("{value:?}"));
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
    values.record(&mut recorded);
    if recorded.is_empty() {
        return;
    }

    let mut extensions = span.extensions_mut();
    let Some(fields) = extensions.get_mut::<EntryFields>() else {
        return;
    };
    fields.merge(recorded);
    let entry_point = fields.entry_point();
    set_entry_point(&mut extensions, entry_point);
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
