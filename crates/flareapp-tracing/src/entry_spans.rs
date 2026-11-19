//! Finds the spans that start a piece of work, and the entry point they describe.
//!
//! A span describes an entry point when it follows the OpenTelemetry conventions
//! for one: a `server` span for a web request, or a `consumer` span for a job.
//! OpenTelemetry has no span kind for a command, so a span with
//! `flare.span_type = "command"` describes one. The layer stores that entry point on the
//! span as a [`SpanEntryPoint`], where logs, reports and the root span of the
//! trace find it.

use std::fmt;

use tracing::Subscriber;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Record};
use tracing_subscriber::registry::{LookupSpan, SpanRef};

use flareapp_core::{EntryPoint, SpanEntryPoint};

/// The handler type of a command span. Flare's protocol asks for a prefix with the
/// language, like `laravel_command` in Laravel.
const COMMAND_HANDLER_TYPE: &str = "rust_command";

/// The fields of a span that decide its entry point.
#[derive(Debug, Clone, Default)]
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
    /// `otel.kind` or `flare.span_type` field, so it can't describe an entry point.
    /// That check reads no values, so other spans cost almost nothing.
    pub(crate) fn read(attributes: &Attributes<'_>) -> Option<Self> {
        let metadata = attributes.metadata();
        let fields = metadata.fields();
        fields
            .field("otel.kind")
            .or_else(|| fields.field("flare.span_type"))?;

        let mut fields = Self {
            name: metadata.name(),
            ..Self::default()
        };
        attributes.record(&mut fields);
        Some(fields)
    }

    /// Adds fields that were recorded after the span was created.
    pub(crate) fn record(&mut self, values: &Record<'_>) {
        values.record(self);
    }

    /// Returns the entry point of the span, or `None` when it isn't a command,
    /// `server` or `consumer` span.
    pub(crate) fn entry_point(&self) -> Option<EntryPoint> {
        if self.span_type.as_deref() == Some("command") {
            return Some(self.command());
        }

        match self.kind.as_deref()? {
            "server" => Some(self.web()),
            "consumer" => Some(self.queue()),
            _ => None,
        }
    }

    /// A command, listed under the name of its span, like `import`. The value is
    /// the command line of the process.
    fn command(&self) -> EntryPoint {
        EntryPoint::current_process()
            .handler_identifier(self.span_name())
            .handler_type(COMMAND_HANDLER_TYPE)
    }

    /// A web request, listed under its method and route, like `GET /users/{id}`.
    /// Without a route it is the method and the path, as Flare's protocol does for
    /// apps without a router.
    fn web(&self) -> EntryPoint {
        let url = self.url.as_ref().or(self.path.as_ref());
        let mut entry_point = EntryPoint::web(url.cloned().unwrap_or_default());

        let method = self.method.as_deref().unwrap_or_default();
        if let Some(route) = &self.route {
            entry_point = entry_point.handler_identifier(join(method, route));
            if let Some(framework) = &self.framework {
                entry_point = entry_point.handler_type(format!("{framework}_route"));
            }
        } else if let Some(path) = &self.path {
            entry_point = entry_point.handler_identifier(join(method, path));
        }

        entry_point
    }

    /// A job, listed under the name of its span, like `handle_order_message`. The
    /// value is the queue it came from.
    fn queue(&self) -> EntryPoint {
        let name = self.span_name();
        let job = self.destination.as_deref().unwrap_or(name);

        EntryPoint::queue(job).handler_identifier(name)
    }

    /// Returns `otel.name` when the span sets it, and the name of the span
    /// otherwise.
    fn span_name(&self) -> &str {
        self.otel_name.as_deref().unwrap_or(self.name)
    }

    /// Stores the value of `field` when it decides the entry point. `value` only
    /// runs for those fields, so other fields aren't formatted.
    fn set<F: FnOnce() -> String>(&mut self, field: &Field, value: F) {
        let slot = match field.name() {
            "otel.name" => &mut self.otel_name,
            "otel.kind" => &mut self.kind,
            "flare.span_type" => &mut self.span_type,
            "http.request.method" => &mut self.method,
            "http.route" => &mut self.route,
            "url.full" => &mut self.url,
            "url.path" => &mut self.path,
            "flare.framework.name" => &mut self.framework,
            "messaging.destination.name" => &mut self.destination,
            _ => return,
        };
        *slot = Some(value());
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

/// Joins a method and a path, like `GET /users/7`. Without a method it is only the
/// path.
fn join(method: &str, path: &str) -> String {
    if method.is_empty() {
        path.to_owned()
    } else {
        format!("{method} {path}")
    }
}

/// Returns the entry point of `span` or of its closest parent that describes one.
pub(crate) fn closest_entry_point<S>(span: &SpanRef<'_, S>) -> Option<EntryPoint>
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    span.scope().find_map(|span| own_entry_point(&span))
}

/// Returns the entry point that `span` describes itself.
pub(crate) fn own_entry_point<S>(span: &SpanRef<'_, S>) -> Option<EntryPoint>
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    span.extensions()
        .get::<SpanEntryPoint>()
        .map(|entry_point| entry_point.0.clone())
}

/// Stores the entry point of a span after its fields changed, or removes it when
/// the span no longer describes one.
pub(crate) fn store<S>(span: &SpanRef<'_, S>, fields: EntryFields)
where
    S: Subscriber + for<'lookup> LookupSpan<'lookup>,
{
    let entry_point = fields.entry_point();
    let mut extensions = span.extensions_mut();
    extensions.replace(fields);
    match entry_point {
        Some(entry_point) => {
            extensions.replace(SpanEntryPoint(entry_point));
        }
        None => {
            extensions.remove::<SpanEntryPoint>();
        }
    }
}
