# Open questions

Questions and requests for teams outside this repo. `docs/design.md` explains the decisions that lead to them.

## Asks for the Laravel team

These are requests for Laravel for Rust. Phase 10 in section 15 of `docs/design.md` describes how `flareapp-laravel` works without them.

1. Capture the stack trace of an `Error` when a reporter is registered. Today `Error::backtrace()` returns a stack trace only when `RUST_BACKTRACE` or `RUST_LIB_BACKTRACE` is on. Without that variable, a report has one frame and no call path.
2. Give a panic the stack trace of the place that panicked. Today the stack trace of a panic starts where Laravel caught the panic, so a report of a panic has one frame.
3. Export the `Panic` error type from the `laravel` crate, with its message and its place. Today the reporter finds a panic by the name of its type, and reads the place from the text of the panic. The docs of Laravel say that this name can change.
4. Give the reporter the details of the request, or the request itself.
5. Tell the reporter when the app called `laravel::report()`. Today the reporter looks for that function on the call stack. A binary without symbols has no function names, so each report of such a binary is not handled.
6. Add a span for the dispatch of a job, like the `laravel_queueing` span of laravel-flare. A span with the target `laravel::queue`, `otel.kind = "producer"`, the name of the job and the queue is enough. Laravel has no hook or event for the dispatch, so `flareapp-laravel` cannot add this span itself.
7. Make the user of a request available to packages, like the `Identify` service.
8. Give packages hooks at the borders of a request: after the global middleware, after the routing, and around the handler. Today the middleware of `flareapp-laravel` record these borders for the phase spans. Middleware that the app adds after the providers can then count in the wrong phase.
9. Set the version of Laravel on the instrumentation scope of the spans. Today Laravel creates its tracer with `provider.tracer("laravel")`, so the scope has a name and no version. Flare recognizes the spans of Laravel by the scope, and requires a scope version. Until then, `flareapp-opentelemetry` sends the version of the Flare client for a scope without a version.
10. Put everything that Flare needs of a job on the job span as OpenTelemetry `messaging.*` attributes, so that Flare needs no mapping that is specific to Laravel. The job span already has `messaging.system`, `messaging.operation.name`, `messaging.operation.type`, `messaging.destination.name` and `messaging.message.id`. The name of the job, the connection and the attempt are only in the fields `job`, `connection` and `attempt` of Laravel, and the attempt is text, not a number.
11. Let a service provider add a span processor next to the OTLP exporter that the `OTEL_*` variables configure. Today a provider can only replace the tracer provider, with `app.logging().tracer_provider(..)`, and that removes the exporter of Laravel. With an added span processor, Flare and another OpenTelemetry backend both get the spans.
