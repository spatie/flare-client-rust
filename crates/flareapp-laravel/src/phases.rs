//! Sends the phases of each request as child spans of the request span: the
//! global middleware, the routing, the middleware of the route group, and the
//! response. laravel-flare sends the same spans for PHP.
//!
//! Laravel has no events for these phases. So middleware of the provider sit at
//! the borders of the phases, and record the time of each border on the request
//! span. When the request span ends, the span processor turns these times into
//! the phase spans, with [`phase_spans`].
//!
//! The global middleware of Laravel runs before the routing, and the middleware
//! of the `web` and `api` groups runs after the routing. The middleware of a
//! single route runs inside the group middleware, so that middleware counts as
//! handler time. The handler has no span of its own, as in laravel-flare.
//!
//! The phase spans are close, but not exact. The app adds the middleware of
//! `with_middleware` after the provider, so that middleware can count in the
//! phase next to its own phase. A route outside the `web` and `api` groups has no
//! span for the routing and the group middleware.
//!
//! The phase spans are off for now. See [`PHASE_SPANS`].

use laravel::http::{Middleware, MiddlewareConfig, MiddlewareGroup, Next, Request, Response};
use opentelemetry::trace::TraceContextExt as _;
use tracing_opentelemetry::OpenTelemetrySpanExt as _;

use flareapp_otlp::{AnyValue, KeyValue, Span, SpanId, SpanKind, now_unix_nanos};

/// Turns the phase spans on or off. The phase spans stay off until the Flare
/// backend knows their span types, like `laravel_otel_routing`.
///
/// While the phase spans are off, the provider does not add [`PhaseMiddleware`].
/// So the request span gets no times, and the app does no work for the phases.
/// The span processor also does not call [`phase_spans`].
///
/// To turn the phase spans on, set this constant to `true`. Then call
/// `assert_phases` again in `tests/app.rs`, and describe the phase spans in the
/// crate docs.
pub(crate) const PHASE_SPANS: bool = false;

/// The target of the request spans of Laravel.
const REQUEST_TARGET: &str = "laravel::request";

/// The attribute with the end of the global middleware.
const GLOBAL_MIDDLEWARE_END: &str = "flare.laravel.global_middleware_end";
/// The attribute with the end of the routing, when the group middleware starts.
const ROUTING_END: &str = "flare.laravel.routing_end";
/// The attribute with the end of the group middleware.
const MIDDLEWARE_END: &str = "flare.laravel.middleware_end";
/// The attribute with the time when the handler returned the response, back in
/// the last group middleware.
const HANDLER_END: &str = "flare.laravel.handler_end";
/// The attribute with the time when the router returned the response, back in
/// the last global middleware. A route outside the groups has no `HANDLER_END`,
/// so the response starts here.
const ROUTER_END: &str = "flare.laravel.router_end";

/// A middleware that records the border of a phase on the request span.
///
/// The times are attributes of the request span, in nanoseconds since the Unix
/// epoch. [`phase_spans`] removes these attributes again.
#[derive(Debug, Clone, Copy)]
pub(crate) enum PhaseMiddleware {
    /// The last global middleware.
    Global,
    /// The first middleware of the `web` and `api` groups.
    GroupStart,
    /// The last middleware of the `web` and `api` groups.
    GroupEnd,
}

impl PhaseMiddleware {
    /// Adds the phase middleware to the end of the global middleware, and to the
    /// `web` and `api` groups. Does nothing while [`PHASE_SPANS`] is off.
    pub(crate) fn register(middleware: &mut MiddlewareConfig) {
        if PHASE_SPANS {
            middleware
                .append(Self::Global)
                .web(Self::add_to_group)
                .api(Self::add_to_group);
        }
    }

    /// Adds the middleware of the groups to the start and to the end of `group`.
    fn add_to_group(group: &mut MiddlewareGroup) {
        group.prepend(Self::GroupStart).append(Self::GroupEnd);
    }

    /// Returns the attributes for the time before the middleware calls the next
    /// middleware, and for the time after the next middleware returns.
    fn borders(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::Global => (GLOBAL_MIDDLEWARE_END, Some(ROUTER_END)),
            Self::GroupStart => (ROUTING_END, None),
            Self::GroupEnd => (MIDDLEWARE_END, Some(HANDLER_END)),
        }
    }
}

impl Middleware for PhaseMiddleware {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let span = sampled_request_span();
        let (before, after) = self.borders();
        if let Some(span) = &span {
            record_time(span, before);
        }

        let response = next.run(request).await;
        if let (Some(span), Some(after)) = (&span, after) {
            record_time(span, after);
        }

        Ok(response)
    }
}

/// Returns the current span when that span is a sampled request span of Laravel.
/// In a middleware, the request span is the current span.
fn sampled_request_span() -> Option<tracing::Span> {
    let span = tracing::Span::current();
    let is_request = span
        .metadata()
        .is_some_and(|metadata| metadata.target() == REQUEST_TARGET);

    (is_request && span.context().span().is_recording()).then_some(span)
}

fn record_time(span: &tracing::Span, key: &'static str) {
    span.set_attribute(key, i64::try_from(now_unix_nanos()).unwrap_or(i64::MAX));
}

/// Turns the times that [`PhaseMiddleware`] recorded on a request span into the
/// phase spans, and removes the times from the request span.
///
/// A phase without both of its times gets no span. A route outside the `web` and
/// `api` groups only gets the global middleware and the response. The span types
/// start with `laravel_otel_`, like `laravel_otel_routing`. laravel-flare uses
/// `php_` types for the same phases, like `php_routing`. The response span has no
/// status code, because the backend counts a `php_response` span with a status
/// code as a request.
pub(crate) fn phase_spans(span: &mut Span) -> Vec<Span> {
    if span.kind != SpanKind::Server {
        return Vec::new();
    }

    let [
        global_end,
        routing_end,
        middleware_end,
        handler_end,
        router_end,
    ] = [
        GLOBAL_MIDDLEWARE_END,
        ROUTING_END,
        MIDDLEWARE_END,
        HANDLER_END,
        ROUTER_END,
    ]
    .map(|key| take_time(span, key));
    let phases = [
        (
            "Global Middleware (before)",
            "laravel_otel_global_before_middleware",
            global_end.map(|_| span.start_time_unix_nano),
            global_end,
        ),
        ("Routing", "laravel_otel_routing", global_end, routing_end),
        (
            "Middleware (before)",
            "laravel_otel_before_middleware",
            routing_end,
            middleware_end,
        ),
        (
            "Response",
            "laravel_otel_response",
            handler_end.or(router_end),
            Some(span.end_time_unix_nano),
        ),
    ];

    phases
        .into_iter()
        .filter_map(|(name, span_type, start, end)| phase(span, name, span_type, start?, end?))
        .collect()
}

/// Removes the attribute `key` from `span`, and returns the time in the
/// attribute.
fn take_time(span: &mut Span, key: &str) -> Option<u64> {
    let index = span
        .attributes
        .iter()
        .position(|attribute| attribute.key == key)?;

    match span.attributes.remove(index).value {
        AnyValue::Int(time) => u64::try_from(time).ok(),
        _ => None,
    }
}

/// Builds the span of a phase of `request`, from `start` to `end`. The phase stays
/// inside the request span. Returns `None` when the phase ends before the phase
/// starts.
fn phase(
    request: &Span,
    name: &'static str,
    span_type: &'static str,
    start: u64,
    end: u64,
) -> Option<Span> {
    let start = start.max(request.start_time_unix_nano);
    let end = end.min(request.end_time_unix_nano);

    (start <= end).then(|| Span {
        parent_span_id: Some(request.span_id),
        start_time_unix_nano: start,
        end_time_unix_nano: end,
        attributes: vec![KeyValue::new("flare.span_type", span_type)],
        ..Span::new(request.trace_id, SpanId::random(), name, SpanKind::Internal)
    })
}

#[cfg(test)]
mod tests {
    use flareapp_otlp::{TraceId, find_attribute};

    use super::*;

    /// Returns a request span from 100 to 200, with the times `times`.
    fn request(times: &[(&'static str, i64)]) -> Span {
        let mut attributes = vec![KeyValue::new("http.request.method", "GET")];
        attributes.extend(
            times
                .iter()
                .map(|(key, time)| KeyValue::new(*key, AnyValue::Int(*time))),
        );

        Span {
            start_time_unix_nano: 100,
            end_time_unix_nano: 200,
            attributes,
            ..Span::new(
                TraceId::random(),
                SpanId::random(),
                "GET /orders",
                SpanKind::Server,
            )
        }
    }

    /// Returns the name, the span type, the start and the end of each span.
    fn summary(spans: &[Span]) -> Vec<(&str, &str, u64, u64)> {
        spans
            .iter()
            .map(|span| {
                let span_type = find_attribute(&span.attributes, "flare.span_type")
                    .and_then(AnyValue::as_str)
                    .unwrap_or_default();

                (
                    span.name.as_ref(),
                    span_type,
                    span.start_time_unix_nano,
                    span.end_time_unix_nano,
                )
            })
            .collect()
    }

    #[test]
    fn a_route_in_a_group_gets_every_phase() {
        let mut span = request(&[
            (GLOBAL_MIDDLEWARE_END, 110),
            (ROUTING_END, 115),
            (MIDDLEWARE_END, 130),
            (HANDLER_END, 180),
            (ROUTER_END, 185),
        ]);

        let phases = phase_spans(&mut span);

        assert_eq!(
            summary(&phases),
            [
                (
                    "Global Middleware (before)",
                    "laravel_otel_global_before_middleware",
                    100,
                    110
                ),
                ("Routing", "laravel_otel_routing", 110, 115),
                (
                    "Middleware (before)",
                    "laravel_otel_before_middleware",
                    115,
                    130
                ),
                ("Response", "laravel_otel_response", 180, 200),
            ]
        );
        assert!(
            phases
                .iter()
                .all(|phase| phase.parent_span_id == Some(span.span_id))
        );
        assert_eq!(span.attributes.len(), 1, "{:#?}", span.attributes);
    }

    #[test]
    fn a_route_outside_the_groups_gets_the_global_middleware_and_the_response() {
        let mut span = request(&[(GLOBAL_MIDDLEWARE_END, 110), (ROUTER_END, 185)]);

        let phases = phase_spans(&mut span);

        assert_eq!(
            summary(&phases),
            [
                (
                    "Global Middleware (before)",
                    "laravel_otel_global_before_middleware",
                    100,
                    110
                ),
                ("Response", "laravel_otel_response", 185, 200),
            ]
        );
    }

    #[test]
    fn a_phase_stays_inside_the_request() {
        let mut span = request(&[(GLOBAL_MIDDLEWARE_END, 250), (ROUTER_END, 260)]);

        let phases = phase_spans(&mut span);

        assert_eq!(
            summary(&phases),
            [(
                "Global Middleware (before)",
                "laravel_otel_global_before_middleware",
                100,
                200
            )]
        );
    }

    #[test]
    fn a_span_without_times_gets_no_phases() {
        let mut span = request(&[]);

        assert_eq!(phase_spans(&mut span), Vec::new());
        assert_eq!(span.attributes.len(), 1);
    }
}
