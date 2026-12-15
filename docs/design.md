# Flare Rust client: design

Status: phases 1 to 10 are done (section 15). Last update: 2026-12-01. The team explains each new phase here before it writes the code.

## 1. Goals

- Report **errors, panics, logs and traces** from any Rust application to Flare.
- Follow **OTLP and the OpenTelemetry semantic conventions** as closely as possible, so Flare can grow into a full OTLP backend without client rewrites.
- Send logs and traces as **OTLP**. Send errors in Flare's **current error format** on `/v1/errors`, and switch them to OTLP once the backend supports it.
- Never crash, block or slow down the host application.
- Simple, idiomatic code that PHP developers can read and maintain.

Non-goals for v1: metrics, profiling, `no_std`, WebAssembly.

## 2. Key decisions

| Topic | Decision | Why |
|---|---|---|
| Data model | Internal model **is** the OTLP data model (Resource, Span, LogRecord, AnyValue). | No translation layer. What we capture is what we send. |
| Errors | Internally, an error is an **exception record** shaped like an OTLP log record with `exception.*` attributes (semconv 1.44). Today it is encoded as **Flare's error JSON on `/v1/errors`**. | The format matches what the PHP and JS clients send. When Flare accepts OTLP exceptions, we only add an encoder; capture code does not change. |
| Wire format | Logs and traces: **OTLP protobuf by default.** OTLP/JSON with `Config::otlp_protocol(OtlpProtocol::HttpJson)` or `OTEL_EXPORTER_OTLP_PROTOCOL=http/json`. The JSON encoder writes 64-bit integers as numbers and roots as `"parentSpanId": null`. Errors: the **Flare error encoder**. | `http/protobuf` is the default of the OTLP exporter spec. JSON stays for debugging and for servers that only read JSON. Numbers and `null` are valid OTLP (receivers must accept them). See section 4.4. |
| OTLP types | Our **own structs** that mirror the OTLP proto 1:1, with serde for JSON. For protobuf, they are copied into the generated types of **`opentelemetry-proto`**, and `prost` writes the bytes. | Capture code and tests work with one small model, and we do not write protobuf ourselves. The cost: `opentelemetry-proto` always pulls in `opentelemetry` and `opentelemetry_sdk`, and it has 2–4 breaking releases a year. |
| Instrumentation | A **`tracing` layer** is the main way we collect logs and spans. | `tracing` is the de facto standard for logging and tracing in Rust. |
| Concurrency | **One background worker thread** fed by a bounded channel. No async runtime required. | Works in sync and async apps. The app never waits on the network. |
| HTTP | `ureq` 3 (blocking, rustls) on the worker thread, behind a `Transport` trait. Certificates are checked against the trust store of the operating system. | Small, no tokio. The trait lets tests swap in a fake transport. The OS trust store also trusts local development certificates and company proxies. |
| Debug output | `tracing-subscriber`'s `fmt` format on stderr, like `2026-10-29T15:14:36.078094Z  WARN flareapp: queue full`. Events go straight to our own subscriber, never to the app's. | Looks the same as the logs of an app that uses `tracing`. The app's subscriber would send our messages to Flare through our own layer, which creates new messages forever. |
| Packaging | **A workspace of small crates**, like Sentry. Users install only `flareapp` and turn on integrations with features. | The compiler enforces the boundaries between parts, each crate only pulls in the dependencies it needs, and crates build in parallel. See section 12. |
| Edition and MSRV | Edition 2024, `rust-version = "1.94"`. | 1.94 is the MSRV of `sqlx` 0.9, which `flareapp-sqlx` needs. One version for the whole workspace keeps CI simple. Current stable is 1.99.1. |

## 3. Rust ideas you will see, in PHP terms

| Rust | PHP equivalent | Used for |
|---|---|---|
| Cargo feature | an optional Composer package, chosen at compile time | `panic`, `tracing`, `log`, `anyhow`, `tower`, `gzip` |
| Trait | interface | `Transport`, `ResolveFrames`, `SpanExt` |
| Drop guard (RAII) | `__destruct` / `register_shutdown_function` | `init()` returns a guard that flushes on exit |
| `static` with a `RwLock` | singleton | the global client |
| Thread-local / future wrapper | per-request container state | the current `Scope` |
| Channel + thread | an in-process queue worker | sending without blocking the app |
| `serde` derive | `JsonSerializable` / spatie/laravel-data | payload structs |
| `Result<T, E>` | a return value that can be an error, instead of throwing | handled errors |
| panic | a fatal error | crashes |

## 4. OTLP-first data model

### 4.1 Data flow

```
app code ─ report_error / glow / scope ─┐
panic hook ─────────────────────────────┤
tracing layer (logs, spans) ────────────┤
                                        ▼
         model: Resource + LogRecord / Span / exception record
                                        │  bounded channel
                                        ▼
            worker thread: resolve backtraces, batch, encode
                                        │
   OTLP protobuf or JSON encoder (logs, spans) · Flare error encoder
                                        ▼
       transport (ureq) ──► ingress /v1/logs, /v1/traces, /v1/errors
```

Logs and spans become OTLP `LogRecord`s and `Span`s and are sent as they are. Errors become exception records, which the Flare error encoder turns into today's error JSON.

### 4.2 Our OTLP structs

The `otlp` module mirrors proto **v1.11.1**: `Resource`, `InstrumentationScope`, `KeyValue`, `AnyValue`, `Span`, `Span.Event`, `Span.Link`, `Status`, `LogRecord`, and the `Export*ServiceRequest` envelopes. This is about 300 lines of plain structs.

For protobuf, `flareapp-otlp` copies these structs into the types of `opentelemetry-proto`. There, ids are raw bytes, a root span has an empty `parent_span_id`, and unset strings are empty. The tests decode the protobuf and read our JSON with the same official types, and both must give the same message.

OTLP/JSON rules we must follow (strict mode):

- `traceId` and `spanId` are **lowercase hex**, not base64.
- Enums (`kind`, `status.code`, `severityNumber`) are **integers**.
- Keys are **lowerCamelCase**.
- 64-bit integers (`*TimeUnixNano`, `intValue`) are canonically **decimal strings**, but "either numbers or strings are accepted when decoding". We write numbers (section 4.4).
- Default values may be omitted in OTLP, but **Flare requires some of them**. We always send `attributes`, `events`, every `dropped*Count`, `scope.attributes` and `"parentSpanId": null` on roots. That is still valid OTLP.
- Never send an envelope with zero spans or zero records.

### 4.3 Errors

**Today: Flare's error JSON on `/v1/errors`.** This is the same format the PHP and JS clients send:

```json
{
  "exceptionClass": "std::io::Error",
  "message": "…",
  "seenAtUnixNano": 1761645600123000000,
  "stacktrace": [{ "file", "lineNumber", "columnNumber", "method", "class",
                   "codeSnippet", "arguments": null, "isApplicationFrame" }],
  "previous": [{ "exceptionClass": "RowNotFound", "message": "…", "stacktrace": [] }],
  "events": [{ "type", "startTimeUnixNano", "endTimeUnixNano", "attributes" }],
  "attributes": { "flat.key": "…" },
  "handled": true,
  "trackingUuid": "uuid-v4",
  "level": "error",
  "traceId": "5b8efaf69a4d3c2b1e0f6a7b8c9daebf",
  "spanId": "051a2b3c4d5e6f70",
  "traceSampled": true
}
```

- **`previous`** holds the causes below the error that names the report, the direct cause first and the root cause last. An error above the naming error wraps it, so it is not a cause and never goes in `previous`. The key is left out when the error has no causes.
  - **Entry**: an `exceptionClass`, a `message` and an empty `stacktrace`, because a Rust cause has no stack frames of its own. The class is the class of `erased_exception_class`, with `Error` as the fallback, because the type of a cause is hidden behind `&dyn Error`. The message is the `Display` output.
  - **`report_error`, `Box<dyn Error>` reports and `error!` events with an `error` field** send the chain below the reported error.
  - **Laravel** names the report after `type_name()`, but `laravel::Error` does not say which error in `chain()` has that type. So the client skips the context messages at the start of the chain (an error without a class, or the private `Message` type of `context()`), takes the next error as the error that names the report, and sends every error below it, also one without a class. When the error that names the report has a `Debug` output without a name, the client takes its direct cause as the naming error instead, and leaves that cause out. The `Message` check reads the `Debug` output, so an error of your own that prints like `Message("…")` is skipped too. A panic has no causes.
  - **`anyhow`** sends no `previous`. Its report is named after the root cause, and the root cause has no cause. The other errors in the chain wrap the root cause, and the message already holds the text of the whole chain.
  - **Limits**: the client follows at most 32 causes, so a chain that points back to itself still ends. Flare keeps the first five, so a report that is too big also keeps only the first five, with the start of each message.
  - **Flare version**: Flare dropped `previous` entries without frames before it accepted them, so the causes only show on a Flare version that accepts them.
- `applicationPath` is the app's `CARGO_MANIFEST_DIR`, set by `config!()`. Flare uses it to shorten file paths.
- `events` holds the timeline: glows (`glow`) and recent logs (`log`). These are Flare's generic event types, the same that spans use (section 8).
- `attributes` is a flat map: resource attributes, the scope's context and user, and request data.
- **Trace link.** A report made inside a trace has the `traceId` and the `spanId` of the active span, in lowercase hex, and `traceSampled`. `traceSampled` is `true` only when the Flare client sends the spans of that trace, and Flare only shows a link to the trace then. In a sampled trace of the `tracing` layer, `spanId` is a span that the Flare client sends: a span past the limit of 1024 spans per trace links to its closest parent span that is sent. The OpenTelemetry bridge drops a span past that limit only when the span ends, so there `spanId` can be a span that Flare does not get. A link to the trace still works, because Flare opens a trace by its `traceId`. A report outside a trace leaves out all three fields.
  - The client reads the trace when it queues the report, on the thread that made the report. The worker thread encodes the report later, and runs in no span. The integration that owns the spans gives the trace through its `SpanSource`: the `tracing` layer sets one with `set_layer_span_source`, and the OpenTelemetry bridge takes over with `set_span_source`. The same `SpanSource` adds the `exception` event to the active span.
  - A log line that becomes a report keeps the trace of the line. The `tracing` layer reads the trace from the span of the event, so an `error!(parent: None, …)` event has no trace link. With the OpenTelemetry bridge, such an event gets the trace of the current OpenTelemetry context, because the layer then has no spans of its own. `flareapp-log` reads the trace of the current span, for log records and for reports.
  - The Flare client also adds an `exception` event to the active span (section 8). An unhandled error, like a panic, also marks the span as failed.

**Rules the backend enforces.** Some of these fail *after* a 201 response, so the report is lost without any error:

| Rule | What breaks otherwise |
|---|---|
| `exceptionClass` is a non-empty string | queued job crashes |
| `attributes` is a non-empty object | 422 |
| `stacktrace` has at least one frame | 422 |
| `events` is always present, even `[]` | treated as an old format → 500 |
| `seenAtUnixNano` is an integer | 422 or job crash |
| `codeSnippet` is an object keyed by line number (`{"12": "…"}`) | wrong line numbers in the UI |
| `flare.entry_point.type` is `web`, `cli` or `queue` | job crashes |
| `flare.language.name` is `PHP`, `javascript` or `rust` | **any other value crashes the job** |
| body at most 550,000 bytes | 422 |

**Later: an OTLP exception log record.** We build every error as an exception record that already follows semconv 1.44 ("exceptions on logs"). Switching to OTLP then only needs a second encoder. The record would map like this:

| Field | Value |
|---|---|
| `eventName` | `exception` |
| `severityNumber` | 21 FATAL: a panic that ends the process (main thread, or `panic = "abort"`)<br>17 ERROR: other panics and reported errors<br>The caller can override the severity on `report_error`. |
| `exception.type` | Rust type name, for example `std::io::Error`, or `panic` |
| `exception.message` | `Display` output of the error, or the panic message |
| `exception.stacktrace` | The backtrace as text, in Rust's own format, so any OTLP backend can show it. |
| `traceId` / `spanId` | The active span. This links the error to its trace. |

OpenTelemetry has **no standard for structured frames or error causes**: semantic-conventions issues #4197, #3458 and #941 are all still open. So the OTLP version needs Flare-specific attributes. The names below are proposals and must be agreed with the backend team:

- `flare.exception.frames`: an array of `{file, line, column, function, module, in_app, snippet}`.
- `flare.exception.handled`: `true` for `report_error`, `false` for panics.
- `flare.exception.id`: a UUID v4, so a user can refer to one specific error.

The active span also gets status `ERROR` and an `error.type` attribute. Optionally (config `exception_span_events`), we also add a span event named `exception`. That matches the semconv `logs/dup` mode.

### 4.4 Choices that keep us valid for both OTLP and Flare

Checked against the Flare docs and the backend code (`~/srv/flareapp.io`) on 2026-10-28. In production, traces and logs are validated by a Cloudflare worker that is not in that repo. The rules below come from the local Laravel validators, which should match.

| Topic | Our choice | Why |
|---|---|---|
| 64-bit integers | JSON numbers | Valid OTLP. Flare **rejects strings** for span timestamps. |
| Default fields | Always sent | Flare requires `attributes`, `events`, `dropped*Count`, `scope.attributes`, `resource.droppedAttributesCount`. |
| Root span parent | `"parentSpanId": null` | Flare requires the key. Protobuf JSON reads `null` as "not set". |
| `scope.version` | Our crate version for our own scopes. A scope of another library keeps its version, also an empty version | The Flare backend reads a missing or empty version as an empty text. |
| Log `scope.name` | The `tracing` or `log` target, one `scopeLogs` entry per target | Flare shows the scope name as the target of a log in Rust projects. |
| Span `scope.name` | `flareapp` for our own spans. A span of the OpenTelemetry bridge keeps the scope of its library, like `laravel`, one `scopeSpans` entry per scope | The Flare backend recognizes the spans of a framework by the scope name. |
| Span `kind`, `links`, `flags`, `traceState` | Sent | Part of OTLP. Flare ignores them silently, so they are safe. |
| Log `body` | Always `stringValue` | A `kvlistValue` body gives a 500 in Flare today. Structured fields go in attributes. |
| Log `severityNumber` | Always 1–24 | Flare rejects `0` (OTLP's "unspecified"). |
| Log `flags`, `eventName` | Sent | Flare ignores them. |
| Stage | `deployment.environment.name`, plus `service.stage` | Flare reads `service.stage`. |
| Host IP | `host.ip` as one string, not the semconv `string[]` | Error reports carry the resource attributes, and Flare's error data types `host.ip` as a string. The PHP client also sends one string. |
| Code location | `code.file.path`, `code.line.number` | Current semconv names. |
| Errors | Flare error JSON on `/v1/errors` | The only error format Flare accepts. OTLP exception records come later (section 4.3). |

**Where Flare is not yet fully OTLP.** These are backend changes needed for the "fully OTLP" goal:

- Accept **string** 64-bit integers. They are the canonical OTLP/JSON form.
- Accept **omitted default fields** (empty `attributes`, zero counts, missing `parentSpanId`).
- Accept structured log bodies (`kvlistValue`, `arrayValue`) and `severityNumber: 0`.
- Store log `eventName` and `flags`, and span `kind` and `links`.
- Accept `host.ip` as `string[]`, the semconv type. Flare tells resources apart by `host.name` plus `host.ip`, so a list must still work for that.
- Accept `Content-Encoding: gzip`. OTLP requires servers to support it. Laravel has no support today, and the worker is unknown.
- Accept protobuf (`application/x-protobuf`), the OTLP default. The client sends it by default. flareapp.io PR #2969 adds it to the local ingress, and flare-ingress-cf-worker PR #10 to the production worker, so that worker must be live before a release.

## 5. Public API

```rust
fn main() {
    // `config!()` fills in your crate's name and version.
    // The API key comes from `FLARE_KEY`, or from `.api_key("…")`.
    let _flare = flareapp::init(flareapp::config!().environment("production"));
    // `_flare` flushes pending data when dropped

    flareapp::configure_scope(|scope| {
        scope.set_user(User::new("42").email("a@b.c"));
        scope.set_context("order", json!({ "id": 7 }));
    });

    if let Err(err) = place_order() {
        flareapp::report_error(&err);
    }

    flareapp::glow("cart updated", Level::Info, json!({ "items": 3 }));
    flareapp::report_message("Stock low", Level::Warning);
    flareapp::flush(Duration::from_secs(2));
}
```

- **`init`** stores a global client and returns a guard. `Client::start` returns a `StartError` when the Flare client cannot start: `NoApiKey`, `NoTransport`, or `Spawn` when the operating system does not start the worker thread. `init` prints that reason in debug mode. Without a client, every call is a cheap no-op.
- **Free functions** (`report_error`, `glow`, …) use the global client. That is the same pattern as Sentry and as Flare's PHP facade.
- **`config!()`** is a macro. It reads `CARGO_PKG_NAME` and `CARGO_PKG_VERSION` of the *app*, not of our crate.
- **Hooks**: `before_send(|report| bool)` can change a report. When the hook returns `false`, the Flare client drops the report. This is the same idea as `filterReportsUsing` / `beforeSubmit`.

### 5.1 `#[flareapp::main]` (phase 6)

A shortcut on top of `init`, for the "Laravel-simple" path:

```rust
#[flareapp::main]
fn main() -> Result<(), Box<dyn Error>> {
    run_app()?;
    Ok(())
}
```

It expands to roughly:

```rust
fn main() -> Result<(), Box<dyn Error>> {
    let _flare = flareapp::init(flareapp::config!());
    let result: Result<(), Box<dyn Error>> = (move || -> Result<(), Box<dyn Error>> {
        run_app()?;
        Ok(())
    })();
    if let Err(error) = &result {
        flareapp::__report_main_error!(error);
    }
    result
}
```

- **Crate**: `flareapp-macros`, a proc-macro crate (Rust requires attribute macros to live in their own crate), built on `syn` 3, `quote` and `proc-macro2`, the same versions `tokio-macros` uses. `flareapp` re-exports it as `flareapp::main` behind feature `macros`.
- **Async**: works on `async fn main` together with `#[tokio::main]`, in either order. Listed first, it puts `init` at the start of the async body; listed second, `tokio` keeps it on the generated sync `main` ("outer attributes are simply streamed as-is"), so `init` runs before the runtime starts.
- **The body runs in a closure when `main` returns a `Result`** (an async closure for `async fn`). So `return` and `?` keep working, and the macro can check the result. The macro does not use an inner function, because lints like `clippy::unnecessary_wraps` check an inner function as if the app had written the function. For other return types, like `()`, `impl Termination` or `!`, the macro keeps the body unchanged after the call to `init`. Rust does not allow `impl Termination` or `!` as the return type of a closure. Generated names use macro hygiene (`Span::mixed_site`), so the generated names cannot clash with names in the app.
- **Errors returned from `main`** are reported before the program exits. Rust only promises `Debug` for that error type, so the report uses the `Error` details when the type has them (`std` errors, `Box<dyn Error>`, `anyhow::Error`) and the `Debug` text otherwise. One trait, `ReportMainError`, is implemented for `&&MainError` (boxed and `anyhow` errors), `&MainError` (types that implement `Error`) and `MainError` (everything else); Rust's method lookup picks the most specific one ("autoref specialization"). The call lives in the `__report_main_error!` macro of `flareapp`, so the app's code gets no lint warnings from it. The error is still returned, so Rust prints it and exits with code 1. The guard is dropped first, so the report is sent before the process ends. A macro only sees the names of types. So the macro reports the error when the return type is named `Result`, like `io::Result<()>` or `anyhow::Result<()>`. An alias with another name, like `type AppResult = Result<(), E>`, hides the `Result`, and an `Err` from such a `main` is not reported.
- **Panics** in `main` are already covered by the panic hook that `init` installs.
- **Configuration**, from least to most specific:
  1. `Config::new()` defaults, filled from environment variables: `FLARE_KEY`, `FLARE_ENVIRONMENT`, `FLARE_TRACES_SAMPLE_RATE`, `FLARE_ENDPOINT`, `FLARE_DEBUG`, and the standard `OTEL_EXPORTER_OTLP_PROTOCOL`. If the environment does not set a variable, Flare reads the value from the `.env` file in the current folder (feature `dotenv`, on by default). Flare does not search parent folders, because a `.env` file there can change the host that receives the API key. Flare only reads the file, with `dotenvy::from_path_iter()`. Flare never calls `set_var`, because `set_var` is `unsafe` in Rust 2024 and changes the environment of the app. Flare trims each value, and a blank value counts as not set. Flare ignores an invalid value and prints a debug message. `Client::start` prints that message, so `.debug(true)` in code also shows the message.
  2. `config!()`: the crate's name, version and application path.
  3. Attribute arguments: `#[flareapp::main(environment = "production", traces_sample_rate = 0.1, debug = true)]`.
  4. `config = my_config`: a function `fn my_config() -> Config` that returns the starting config, instead of `config!()`. Use it for anything that needs code, like `before_send`. Start it with `flareapp::config!()`. The attribute arguments still apply on top.

  Code wins over environment variables, the same rule as Sentry: an environment variable only fills in what the code did not set. Environment variables win over the `.env` file, so a deployment that sets them works the same with or without the file.
- **Why Flare reads `.env` itself**: the macro starts Flare before `main` runs, so an app cannot call `dotenvy::dotenv()` first in `main`. Without this, an app that does gets no error and Flare sends nothing. Sentry does not read `.env`, but `sentry::init` is a normal call in `main`, so loading the file on the line before it works.
- **Compile-time checks**: unknown arguments, wrong value types and arguments that are set twice are compile errors. The error points at the argument, and lists the valid arguments.
- **Crate path**: macro output refers to `::flareapp`. Apps that rename the dependency pass `crate = "path"`, like `serde`'s `#[serde(crate = "…")]`.
- **No `tracing` option**: installing a `tracing` subscriber stays the app's choice.
- **Tests**: `trybuild` checks that correct uses compile and run (also with `#[tokio::main]` before and after), and that mistakes give the expected error messages. Tests in `flareapp` run functions marked with the macro against a fake transport.
- **Laravel Omega** apps probably will not use the macro: like `laravel-flare`'s service provider, a `flareapp-omega` crate would start Flare in the application bootstrap. They share the same `FLARE_*` environment variables.

## 6. Capturing errors

**Panics** (feature `panic`, on by default):
- `std::panic::set_hook`, wrapping the hook the app already had.
- Captures the message, the location, the thread name and a backtrace. The panic report has no thread id, for the reason given in section 7.
- Sends **synchronously**, with a timeout, because the process may end right after the hook returns.

**`Result` errors**:
- `report_error<E: ReportableError + ?Sized>(&E)` uses `type_name::<E>()` for `exception.type`. `ReportableError` covers every `'static` error type and `dyn Error`. The Flare client needs `'static` to look up the real type of a `dyn Error`. The name leaves out each `Box`, `Arc` and `&'static` reference around the error. So `report_error(&error)` and `report_error(&Arc::new(error))` give the same class. A `dyn Error` has no type name, like the error in an `Arc<dyn Error + Send + Sync>`. The report then uses the class of `erased_exception_class`, the same as for `Box<dyn Error>` below.
- The type name comes from the compiler and can change between Rust versions: `io::Error` is `std::io::error::Error` before Rust 1.99 and `core::io::error::Error` from 1.99. Flare groups errors by class, so a Rust upgrade can start new groups for some errors.
- For `Box<dyn Error>`, the type is not known at runtime. A `std::io::Error` is found with a downcast, also inside an `Arc<dyn Error>`, and keeps its type name. For other errors, we use the name at the start of the error's `Debug` output: the struct or enum variant name for derived `Debug`, or a path like `reqwest::Error` that some crates print in their own `Debug`.
- It returns `Option<ReportId>`: the tracking UUID, so an app can show "error id: …". It returns `None` when the Flare client is disabled or `before_send` dropped the report. It also returns `None` when the queue was full or the worker thread had stopped.

**`anyhow`** (feature `anyhow`): uses the backtrace that `anyhow` captured when the error was created, which is better than one captured at report time. That backtrace is a `std::backtrace::Backtrace`, and the standard library gives that type only as text. The Flare client formats the text with `{:#}`, the full format, because only the full format has the address of each frame. So Flare can also resolve that backtrace for a stripped binary. When `anyhow` captured no backtrace, the stack trace is captured at report time.

**Stack frames**:
- **Capture**: the caller thread only takes raw addresses (`backtrace::Backtrace::new_unresolved`), which is cheap. Resolving names, files and lines happens on the worker thread. The worker thread turns each `Report` into a `ResolvedReport` before it batches the report. Only a `ResolvedReport` can be encoded, so a report never goes out without its frames. When the code that resolves the frames panics, the worker thread catches the panic, and the report gets the report location as its only frame. A panic inside the `backtrace` crate poisons the global lock of that crate, and every later call of the crate then panics. So after that panic, the Flare client stops calling the `backtrace` crate, and later reports also get only the report location.
- **Addresses**: a frame sends its return address as `instructionAddr`. The report lists the loaded binaries and libraries that hold those addresses as `debugImages`, each with a `debugId`, `imageAddr`, `imageSize` and `codeFile`. `codeFile` is the path of the binary or library, so Flare can show which library a frame is in and tell system libraries apart from the binaries of the app. It is left out when the operating system gives no path, like for the main binary on Linux. Flare uses them to resolve frames with an uploaded debug file. An address with no symbols still gets a frame, because almost no address of a stripped Linux binary has a symbol. An address with several functions, because the compiler inlined them, is not sent: Flare replaces a frame that has an address with all functions at that address, so they would show up several times. Those frames keep what the SDK resolved, without a code snippet. A binary without a debug ID, like a Linux binary built without a build ID, is left out of `debugImages`. On Windows, `imageAddr` is the module base, because Flare reads `instructionAddr - imageAddr` as an offset from the module base. The `findshlibs` crate gives the address of the first code section instead, so the Flare client moves the start down to the module base. A Windows module without code matches no address.
- **Text stack traces**: `flareapp_backtrace::from_std_backtrace` reads the text of a `std::backtrace::Backtrace`, for `anyhow` and Laravel. The full format of `{:#}` prints one line for each function, with the address of the frame. So the inlined functions of one frame repeat the address of the frame, and these functions get no address, with the same rule as above. A function that calls itself from the same line repeats the address too, so a repeat of the first function of a frame starts a new frame. The full format adds hashes and types to the names, like `std[15f51b41b433de00]::rt`, `::h1a2b3c4d5e6f7a8b` and `5usize`. The Flare client removes these parts, so the names are the same as in the short format. The report gets `debugImages` for the addresses, like a native capture. The short format of `to_string()` has no addresses, so its frames have no `instructionAddr`.
- **Names**: demangled. `app::orders::OrderService::create::h1a2b…` becomes module `app::orders::OrderService` and function `create`.
- **In-app**: a frame is not in-app when its path has the shape of std (`/rustc/<commit>/` or `rustlib/src/`) or of a dependency that Cargo downloaded (`registry/src/<index>/<crate>-<version>/` or `git/checkouts/`). The whole shape must match, so an app folder like `crates/registry/src` stays in-app. Cargo's folder is matched without `.cargo`, because Docker images use `/usr/local/cargo`. The code of the Flare crates is never in-app, also when an app uses them through a path dependency, whose path has no dependency shape. They are found by the crate folder of the file, like `flareapp-tower` in `…/flareapp-tower/src/lib.rs`. Frames from the panic and backtrace machinery are dropped. `Config::app_crate` marks a crate as in-app, also when it is a dependency. The only frame of a report from a log line, the place of the log line, gets the same check, so a line that a dependency logs, like `tracing-panic` or `tower-http`, is not in-app.
- **Panics**: the stack trace starts at the code that panicked. Apps and crates like `color-eyre` often wrap the panic hook, so their hook sits between the Flare hook and the panic machinery. Removing internal frames from the top would stop at that hook, and Flare would put every panic in one group. So everything down to the last standard library function that starts the panic goes (`core::panicking::*`, `rust_begin_unwind`, `std::panicking::begin_panic`). `std::panicking::catch_unwind` is not one of them: it runs below the app code. Helpers like `Option::unwrap` sit between the panic machinery and the panic location, so the frames above the location go too.
- **Report location**: `report_error`, `report_message`, the panic hook and `#[flareapp::main]` know the exact place of the report from `#[track_caller]` or the panic. Optimized builds lose the frame of a function the compiler inlined, like the body of an `async fn`, and the standard library's own backtrace has the same gap. When no frame points at the report location, that location becomes the top frame. It has a file and line, but no function name. Rust gives that path relative to the workspace root, like `crates/app/src/main.rs`. The SDK joins it with the root, so it matches the absolute paths in the debug info and Flare groups both the same. `config!()` finds the root from `CARGO_MANIFEST_DIR` and `file!()`; with `--remap-path-prefix`, set `Config::workspace_root` to the new prefix.
- **Snippets**: not sent. A deployed app does not have its source files, so `codeSnippet` is always `null`. Code can only be shown once Flare has a debug-file and source upload (see "Parked").
- **Arguments**: not possible, because Rust has no runtime reflection.

**Release builds**: Flare has no debug-file upload for Rust, so frames are resolved in the client, and apps must ship with debug info:

```toml
[profile.release]
debug = "limited"
```

Without it, frames still have function names (release builds keep the symbol table), but no files or lines. With `"line-tables-only"`, frames have files and lines, but function names have no module path (`create` instead of `my_app::orders::OrderService::create`). The internal frames at the top of the stack are then found by the crate folder of their file instead. Sentry needs debug info at build time too, but lets you strip it from the binary and upload it with `sentry-cli`; Sentry's servers then resolve the frames and show code from the uploaded sources. See "Parked" in section 16.

## 7. The `tracing` layer

Feature `tracing`. One `tracing_subscriber::Layer` collects the data below. An app that adds the layer twice does not panic: the second layer replaces the data that the first layer stored on a span.

- **Logs**: each event becomes a `LogRecord`.
  - `body` is the message. The other fields become attributes.
  - Records get `code.file.path`, `code.line.number` and `thread.name`. There is no `code.function.name`: `tracing` and `log` give the module, file and line of a call, but not the function. There is no `thread.id`: OpenTelemetry wants a number, and `ThreadId::as_u64` is nightly-only.
  - `traceId` and `spanId` come from the current span.
- **Spans**: each span becomes an OTLP `Span`, with its parent, timings and fields as attributes.
- **Breadcrumbs**: the last N events (default 100) stay in the current scope, so an error report carries the recent timeline.
- **Errors (optional)**: with `report_errors(true)`, `error!` events are reported too. An event whose `error` field holds a `&dyn Error` is reported as that error: the class is the name at the start of its `Debug` output (a `&dyn Error` has no type name), the message is its `Display` output, the `source()` chain goes in `previous` (section 4.3), and the context holds the event's message and fields under `log`. A shared error handler logs all errors on one line, so without this every error would land in one Flare group. Other `error!` events are reported like `report_message`, with class `Log`. An event without a message, like the one of `#[instrument(err)]`, uses the text of its `error` field as the message.

We support the same special fields as `tracing-opentelemetry`, so existing instrumentation works as-is: `otel.name`, `otel.kind`, `otel.status_code`, `otel.status_description`.

Severity mapping uses the lowest number of each OTLP range:

| `tracing` level | `severityNumber` | `severityText` |
|---|---|---|
| TRACE | 1 | `TRACE` |
| DEBUG | 5 | `DEBUG` |
| INFO | 9 | `INFO` |
| WARN | 13 | `WARN` |
| ERROR | 17 | `ERROR` |

The `log` crate (the older logging standard) gets a small bridge with the same mapping. That is feature `log`.

**Docs requirement:** the crate docs of `flareapp-log` (and the README) explain why Rust has both `log` and `tracing`, and when to use which integration: apps on `tracing` use `flareapp-tracing`, which also gets `log` lines through the `tracing-log` bridge; only `log`-only apps need `flareapp-log`.

## 8. Traces

Tracing is off until `Config::traces_sample_rate(rate)` is set. The `flareapp-tracing` layer turns `tracing` spans into OTLP spans, sent with the phase 1 encoder to `/v1/traces`.

- **IDs**: random 16-byte trace ids and 8-byte span ids, never all zero.
- **Span level**: only spans at INFO or above are traced, like the default span filter of `sentry-tracing`. Dependencies create DEBUG spans for their internals, like the `request` span of `tower-http`, and these would fill every trace. `FlareLayer::spans(level)` changes the level. A skipped span gets no Flare data, but its children are kept: child spans, events, reports and `traceparent` use the closest parent span that is traced. A child span with no traced parent starts a new trace.
- **Sampling**: decided once, at the root span. A remote parent's decision (`traceparent`) always wins. Unsampled spans only get ids: their fields are not recorded and nothing is sent. A root span always records its details, so a remote parent set right after creation can still turn sampling on.
- **Whole traces**: Flare joins the spans of one trace across requests. Still, finished spans wait until the local root (the first span of the trace in this process) closes, and then the whole trace goes out as one unit, so a trace usually takes one request. Batches hold whole traces. If a batch is too large, the exporter splits the batch between traces, never inside one trace. A span cannot close after its root span. The `Registry` keeps a reference to the parent of each child span until the child closes, so the local root always closes last. The real trap is the opposite. A long-lived child span keeps the whole trace waiting. An example is a task that the app spawns with `.in_current_span()` and that runs longer than the request. The root span then looks longer. If a child span never closes, the trace is never sent. So the docs advise one root span per unit of work.
- **Limits**, matching PHP and JS: 1024 spans per trace, 128 attributes per span, 128 events per span. Anything dropped is counted in the `dropped*Count` fields.
- **Special fields**, the same as `tracing-opentelemetry`: `otel.name`, `otel.kind`, `otel.status_code`, `otel.status_description`. An `error!` event inside a span sets its status to Error, unless the status was set explicitly. OpenTelemetry allows a status description only with the Error status, so the layer drops the description of a span with another status.
- **Span events**: events at INFO or above inside a sent span become `log` events (`log.message`, `log.level`, `log.context`). A report made inside a span adds an `exception` event (`exception.type`, `exception.message`, `exception.handled`, `exception.id`). Only a report that the Flare client queued adds the event, so a trace does not link to a report that did not fit in the queue. The report of an `error!` event goes to the span of the event, also for `error!(parent: &span, …)`. An unhandled report, like a panic, also sets the status of the span to Error. `log` and `exception` are Flare's generic event types, so the trace viewer shows them as log and exception rows. Core calls the layer through the `SpanSource` that `layer()` sets with `set_layer_span_source`; the layer finds the current span through the subscriber's `Registry`.
- **Propagation**: W3C `traceparent`. `SpanExt::set_parent_from_traceparent` continues an incoming request's trace; `current_traceparent()` gives the header for an outgoing request. Outgoing flags are `01` or `00` only, because the Level 2 random-id flag (`02`) makes Flare's PHP client read the trace as not sampled.
- **`SpanExt`**: `set_attribute` adds an attribute whose name is only known while the app runs, like one attribute for each request header. `record_error` adds an `exception` event and marks the span as failed, without an error report. `is_recorded` returns `true` when the Flare client keeps the details of a span. Code uses it to skip the work for attributes that Flare drops, like the header attributes of a request span that is not sampled.
- **Outgoing HTTP spans** (the reqwest middleware): kind `client`, named after the method only, like `GET`, as OpenTelemetry asks: the host or the path would make many span names. A method outside RFC 9110, RFC 5789 (`PATCH`) and `QUERY` becomes `_OTHER` in `http.request.method`, with the real one in `http.request.method_original`, and the span is named `HTTP`. Incoming request spans use the same rule (section 9). The span gets `server.address`, `server.port` (the default port of the scheme when the URL has none), `url.full` and `http.response.status_code`. A 4xx or 5xx response, or a call without a response, sets the status to Error and `error.type`: the status code, like `503`, or the kind of failure, like `timeout` or `connect`.
- **Span types** (`flare.span_type`): Flare's generic types. Flare's backend picks the same types for stock OpenTelemetry spans (flareapp.io PR #2969), and the layer uses the same rules, in the same order:

  | Type | Set when | Flare list |
  |---|---|---|
  | `query` | `db.system.name`, `db.query.text` or `db.statement` (sqlx queries) | Queries |
  | `request` | kind `server` with `http.request.method` (the tower and actix middleware) | Routes |
  | `http_client` | kind `client` with `http.request.method` (the reqwest middleware) | External HTTP |
  | `operation` | a root span of kind `internal` that matches nothing above | Operations |

  Other spans get no type, and Flare picks one: a child span with `code.module.name` becomes a `function`, and a root span of kind `consumer` becomes a `job`. Flare stores a type it does not know, like the old `rust_request`, as `unknown` and never lists it. A `flare.span_type` field always wins, for example `job` from a job integration. Root spans are operations unless they set `command` themselves, which also makes them the command entry point of their errors and logs. Flare lists them under Commands, grouped on `process.command`. The root span also gets the `flare.entry_point.*` attributes of its work (see the entry point row in the resource table). Every span typed `command` gets the `process.command` that Flare groups Commands on: the span name, like PHP sends the Artisan command name. Entry point fields the span sets itself win.
- **sqlx queries**: sqlx creates no spans. It logs one DEBUG event per query, with the target `sqlx::query` and the fields `summary`, `db.statement`, `rows_returned`, `rows_affected` and `elapsed_secs` (the same in sqlx 0.7, 0.8 and 0.9). The layer turns each event into a finished `query` child span of the event's span: kind `client`, the SQL as the name (like Flare's PHP client) and as `db.query.text`, `db.response.returned_rows`, and a start time `elapsed_secs` before the event. The event does not become a span event, and does not fail the span. The event does not say which database the query runs on or whether it failed, so these spans have no `db.system.name` and no error status. A filter on the whole subscriber that drops DEBUG events also drops the queries, so the docs show how to filter the log output only. A slow query is the same event at WARN, with the message `slow statement: execution time exceeded alert threshold`. Like any WARN event, it is still a log record and a breadcrumb. Flare has no idea of a slow query: it ranks queries by their duration.
- **The sqlx pool** (`flareapp-sqlx`): `flareapp_sqlx::Pool::from(pool)` wraps a sqlx 0.9 pool, like the `sqlx-otel` crate does. Queries on the pool, on its `acquire()` connections and in its `begin()` transactions get an INFO `query` span of kind `client`. The span gets `db.system.name` (`postgresql`, `mysql` or `sqlite`; Flare reads the SQL dialect from it, and treats queries without it as MySQL), and `db.namespace`, `server.address` and `server.port` from the connect options of the pool (SQLite has none). The SQL is the name and `db.query.text`. sqlx takes the SQL out of a query when it runs it, so the wrapper takes the query apart first, like the `RebuiltQuery` of `sqlx-otel`, and passes sqlx the parts. A query that fails before it runs, like on a pool timeout, still has its SQL. `db.response.returned_rows` counts the rows. A failed query gets the status Error, which is what Flare reads, `error.type` (the database's error code, like the SQLSTATE `23505`, or the sqlx error variant), `db.response.status_code` for database errors, and an `exception` event with the message, because Flare does not show the status message. The `exception.type` of that event is the variant name of the sqlx error, like `Database`, which is also the class that an error report of the same error gets from its `Debug` output. `SpanExt::record_error` adds that event without sending a report. The wrapper never enters its span. The SQLite driver gives a copy of the current span to its worker thread with each command, and a span closes when its last copy is dropped. An entered query span then sometimes closed late, on the worker thread, with a duration that is too long: 12 to 25 of 3200 queries in `tests/stress.rs`. Sentry has the same problem (getsentry/sentry-rust#1354). So the sqlx event of a wrapped query comes in the parent span. The wrapper tells the layer the SQL of its span (`expect_sqlx_event`, hidden), and the layer then makes no event span for a sqlx event with that SQL in the parent. It also links the log record of the event, like the slow-query warning, to the query span. The parent keeps at most 32 of these, because nothing takes them out when the app turns the sqlx events off. The layer also makes no event span for a sqlx event inside a span with `db.system.name`, like a database span that the app makes itself. Each database needs a feature (`postgres`, `mysql`, `sqlite`), because each driver keeps the database name in its own connect options. The features depend on the driver crates, like `sqlx-sqlite`, and not on `sqlx/sqlite`, so they do not change how the app links SQLite.
- **Source**: every span gets `target`, `code.module.name`, `code.file.path` and `code.line.number`, the names that `tracing-opentelemetry` uses. Flare shows them in the trace viewer.
- **Flags**: bit 0 is the sampled flag, bit 8 is always set, and bit 9 is set when the parent came from a `traceparent` header. Flare reads bit 9 to tell the first span of a service apart from a child span.

## 9. Resource and attributes

The resource is detected once at `init`.

| Attribute | Source |
|---|---|
| `service.name` | config, or the app's package name via a macro |
| `service.version` | config / `config!()` |
| `git.hash` | config, or `config!()` at compile time from `FLARE_GIT_HASH` or the CI's commit variable. Flare shows its first 7 characters as the application version, in place of `service.version`. |
| `git.branch`, `git.tag` | with `git.hash`, read by the worker thread at startup when no hash is set: it runs `git` in the application path, if that folder exists, with a 1 second limit for all commands. The tag is the newest tag in the repository, as in the PHP client. We leave out PHP's message, remote and dirty state on purpose. Not at compile time, because a proc macro that runs `git` makes Cargo rebuild the app after every commit. Production builds usually run without the source, so they rely on the compile-time hash. |
| `deployment.environment.name` | config (also sent as `service.stage` until Flare reads the semconv name) |
| `telemetry.sdk.name` / `.language` / `.version` | our crate name, `rust` (a defined value), our version |
| `process.runtime.name` / `.version` | `rustc` and the compiler version, read by our build script |
| `process.pid`, `process.executable.name`, `process.executable.path`, `process.command_args` | `std::process`, `std::env` |
| `host.name`, `host.arch`, `os.type` | `gethostname`, and the target the app was built for |
| `host.ip`, `os.name`, `os.version`, `os.description` | only with feature `host-details`. `host.ip` is the address of the network interface with the default route: IPv4 first, then IPv6, never loopback or link-local. The OS fields come from `/etc/os-release` on Linux, `SystemVersion.plist` on macOS and the `os_info` crate on Windows. |
| `flare.language.name` / `.version` | `rust` and the compiler version, the same as `process.runtime.version`. A backend that does not have `rust` in its language enum crashes report processing after a 201. |
| `flare.entry_point.*` | On errors, logs and root spans, from one order. First, the innermost nested scope that has an entry point: one from `flareapp::with_scope` or `with_flare_scope`, which the tower and actix middleware use for each request. Second, the closest `tracing` span that has an entry point: `otel.kind = "server"` is `web`, listed under method and `http.route`; `otel.kind = "consumer"` is `queue`, listed under the span name, with `messaging.destination.name` as value; `flare.span_type = "command"` is `cli`, listed under the span name, because OpenTelemetry has no span kind for commands. Third, the app-wide scope set with `configure_scope`. Last, the process (`cli`, the command line). `otel.kind` is read in any case. A `server` span with neither `url.full` nor `url.path`, like a gRPC span with only `rpc.*` fields, is not a web entry point, so the next source applies. The closest span wins, so a job inside a command is a job. The app-wide scope comes after the spans on purpose. A worker command can set its own entry point in the app-wide scope, and each job that the worker runs still gets the entry point of its job span. The docs of `EntryPoint` list the same order. `EntryPoint::current_process()` lets an app without the `tracing` layer name its command on the scope. Every entry point gets a `handler.identifier`, with the protocol's defaults when none is set: the path for `web` (`METHOD /path` from the middleware), the executable name for `cli`, the job name for `queue`. A `cli` entry point without a handler type gets `rust_command` when the app sets the identifier (on the scope, or with a command span), and `rust_binary` when the identifier defaults to the executable name (like PHP's `php_script`). Framework handler types are `<framework>_route`. |

**Per-request data** comes from the web integrations (feature `tower`, which works with axum, and feature `actix`). Both read the request into a `RequestDetails` of `flareapp-web`, so they send the same attributes:
- **Request**: `http.request.method`, `url.full`, `url.path`, `url.query`, `http.route`, `client.address`, `user_agent.original`, request headers. Error reports get the headers as one `http.request.headers` object. Request spans get one `http.request.header.<name>` attribute per header, the OpenTelemetry name, with a list of values. Flare's trace view reads that name first. A request span that is not recorded (`SpanExt::is_recorded`) gets no header attributes, because Flare drops them.
- **Query privacy**: `flareapp-web` redacts `token`, `password`, `password_confirmation`, `code` and OpenTelemetry's signed-URL credentials by default. `Config::censor_query_parameters` adds exact names, like PHP's additive censor configuration. Names are URL-decoded and matched without ASCII letter case. Every matching occurrence becomes `REDACTED`, while unrelated parameters keep their bytes. The same redaction covers `url.full`, `url.query`, request entry points and outgoing reqwest spans. Paths, fragments, arbitrary attributes and error messages need separate scrubbing. `Report::set_message` lets `before_send` scrub the top-level message. `set_previous` handles causes separately. PHP's `censorBodyFields` defaults include password fields and apply to query data copied into request body attributes, but PHP's URL attributes still contain the raw query. Rust deliberately protects URL attributes by default too.
- **URL**: behind a proxy, the URL has the host and the scheme that the client used. The tower middleware reads them from the `Forwarded` header (RFC 7239) first, then from `X-Forwarded-Host` and `X-Forwarded-Proto`, and then from the request itself. A header with a list, like `X-Forwarded-Proto: https, http`, gives its first value, which comes from the proxy that the client connected to. The actix middleware gets the same result from the `ConnectionInfo` of actix-web.
- **Client IP**: `client.address` is the address of the connection, like `REMOTE_ADDR` in PHP. It is sent by default, like PHP, and `Config::censor_client_ips(true)` turns it off, together with the headers that proxies use to pass it on, like `X-Forwarded-For`. actix gives it with `peer_addr()`. axum only has it in `ConnectInfo` when the app serves with `into_make_service_with_connect_info::<SocketAddr>()`, so `flareapp-tower` turns on axum's `tokio` feature. Plain tower apps do not send it.
- **Response**: `http.response.status_code`.
- **Span name**: the method and the route, like `GET /users/{id}`. Without a route, only the method, as OpenTelemetry asks: the path would give every user a span name of its own. An unknown method, like `PURGE`, becomes `_OTHER` in `http.request.method`, with the real one in `http.request.method_original`, and `HTTP` in the span name.
- **Types that enforce the rules**: the `headers` field of `RequestDetails` is a `RedactedHeaders`, and only `redact_headers` creates that type. The `client_address` field is a `ClientAddress`, and only the function `client_address` creates that type. That function returns `None` when `censor_client_ips` is on. So a web integration cannot send raw headers, or an IP address that the app censors: that code does not compile.
- **Span and scope**: `RequestDetails::into_span_and_scope` returns the root span and the scope of a request. The function redacts the URL once, and both the span and the scope get that redacted URL. `RequestDetails::run_request` calls the inner service inside the span and the scope of the request. So the synchronous part of `Service::call`, like an inner middleware, changes the scope of the request and not the app-wide scope. `RequestDetails::set_url` builds the URL, the path and the query in one place. `set_url` leaves out the query when the query is empty, and turns an empty path into `/`.

**Redaction**: we start from PHP's defaults:
- headers: `Authorization`, `Cookie`, `Set-Cookie`, `API-KEY`, `X-CSRF-TOKEN`, `X-XSRF-TOKEN`. We add `Proxy-Authorization` and `X-API-KEY`.
- body fields: `password`, `password_confirmation`

A redacted header gets the value `<CENSORED:string>`, like the placeholder of the PHP client. The part after the colon is the type of the value that the placeholder replaces.

URLs follow OpenTelemetry: the user name and password become `REDACTED`, and so do the values of the URL parameters `X-Amz-Signature`, `X-Amz-Credential`, `X-Amz-Security-Token`, `AWSAccessKeyId`, `Signature`, `sig` and `X-Goog-Signature`. The names ignore ASCII letter case, so the lowercase `signature` of a Laravel for Rust signed URL also matches. This applies to incoming requests and to reqwest calls. A query without a signed parameter stays as it is.

## 10. Transport

All of this happens on the worker thread.

- **Errors** go to `/v1/errors` right away, one per request, not batched.
- **Logs and spans** are batched. A batch of logs is sent at 100 records or every 5 seconds, whichever comes first (the same defaults as the JS client, configurable). A batch of traces waits 5 seconds too, but has no count: only the size of a request limits the batch, because each process sends traces at most every 20 seconds (see below). The size of 800 KB does not send a batch. 800 KB is the largest size of one request body. If a body is larger, the exporter halves the number of records until the body fits. If one trace alone is over 800 KB, the exporter drops that trace whole, with a warning in debug mode.
- **Queue**: bounded. When it is full, the Flare client drops the record, and prints a warning in debug mode. The Flare client never blocks the app.
- **Success** is any 2xx. Flare answers **201**. Plain OTLP servers answer 200.
- **Retries**, following OTLP/HTTP:
  - Retry only on **429, 502, 503, 504** and on connection errors.
  - Use exponential backoff with jitter. Count the delay from the end of the failed request.
  - Honor `Retry-After` (seconds or an HTTP date).
  - Never retry other status codes or a partial success.
  - Each request times out after 10 seconds.
- **TLS**: certificates are checked against the trust store of the operating system (`rustls-platform-verifier`), not a built-in root list. Local stacks with their own certificates, like `https://flareapp.io.test`, work without extra setup.
- **Rate limits** (Flare, per API key):
  - errors: 100/min, plus spike protection at 60/min per project
  - traces: **15/min**
  - logs: 100/min

  A 429 from the edge sends `Retry-After: 60`. The worker **never sleeps** for that. A 429 with a used-up quota is different. Flare then sends the quota header of the signal with the value `1`: `x-error-quota-reached`, `x-trace-quota-reached` or `x-log-quota-reached`. Flare sends these headers on every response, with `0` when quota is left. A retry cannot succeed before the quota resets, so the worker drops that batch, and a flush does not wait for it. Before, a full trace quota made every shutdown wait 5 seconds, and Laravel then logged `Spans couldn't be exported before exiting`. The worker pauses only that signal ("not before" time) and keeps batching. When the buffer of a signal is full, the oldest record is dropped, with a warning in debug mode. Flare allows 15 trace requests a minute for each API key, and the processes of an app share the key. So each process sends traces at most every 20 seconds (3 requests a minute), also when a batch is full or a retry is due. That sets a ceiling: one process sends at most 800 KB of traces every 20 seconds, about 40 KB a second. A busy app above that ceiling fills the queue of 1024 traces, and the oldest traces drop. Such an app needs a lower `traces_sample_rate`. A failed request counts as a request too. Only a flush sends the waiting traces right away, and only when no retry is planned.
- **Partial success**: an OTLP server can accept a request and still reject some records, or send a warning. A transport returns the body of the response as bytes (`Response.body` is a `Vec<u8>`), so the worker thread reads the partial success from protobuf and from JSON responses. In debug mode, it prints the number of rejected records and the message. The ureq transport reads at most 16 KB of the body.
- **Transport errors**: a transport returns a `TransportError` only when no HTTP response came back, like on a connection error. An HTTP error status is a `Response`. A `TransportError` shows the message of the wrapped error, and returns the cause of the wrapped error as its source. So a tool that prints the whole chain of causes shows each message once.
- **Panics in the transport**: the worker thread catches a panic in the transport. The request then fails like a request with a connection error, and the worker thread keeps running.
- **Size**: an error report is trimmed to 512 KB: drop frames from the bottom of the stack, keep the first five causes and shorten the messages, then drop the timeline. Flare rejects error bodies over 550,000 bytes.
- **gzip** (feature `gzip`): `Content-Encoding: gzip`. Not supported by Flare's ingress today, so it waits for the backend.
- **Auth**: `x-api-token` header. Traces and logs need the **private** API key.
- **Flush**: `flush(timeout)` and the drop guard wait until the data that was queued before the call is sent. Data that arrives later goes out on the normal schedule. A flush returns `false` right away when the rest can only be retried after the timeout. The default timeout is 2 seconds.
- **Order**: the worker takes all waiting messages off the queue before it sends, and sends error reports first, because the process can end soon after a panic.
- **The worker thread itself**: integrations skip their work on the worker thread. The HTTP client on that thread also writes logs, and a capture of those logs creates new logs to send, without end. The worker thread sets a thread-local flag when it starts, and `is_worker_thread` reads that flag. The name of the thread, `flare-worker`, only shows in debuggers and panic messages, because an app thread can have the same name.

## 11. Scope: per-request state

A `Scope` holds the user, context, glows, log breadcrumbs, attributes (like request data) and the entry point.

- **App-wide**: `configure_scope` outside any other scope changes the scope every report gets.
- **Sync code**: a thread-local stack. `with_scope(|scope| …, || work())` pushes a scope for one unit of work.
- **Async code**: `future.with_flare_scope(scope)` (`ScopeFutureExt`) installs the scope on the current thread for every poll and takes the scope back after the poll. So the scope follows the request across `.await` points and threads. `with_flare_scope` works with any runtime. The tower and actix middleware use `WithScope::build`. `WithScope::build` also puts the scope on the stack while the inner service creates its future.
- **Changes**: `configure_scope` never holds a lock while its closure runs, so the closure can call the Flare client. On the app-wide scope, `configure_scope` runs the closure on a copy, and then applies only the changes. Two calls at the same time keep the changes of both calls. When both calls change the same field or key, the call that ends last wins. A nested scope works the same way. The closure runs on a copy of the settings of the scope, while the scope stays on the stack. So a report from inside the closure gets the whole scope, and a panic in the closure loses nothing. Other code can add a glow or call a nested `configure_scope` in the meantime. `configure_scope` keeps these changes too.

## 12. Crate layout

The repo is a Cargo workspace: a set of crates that are built together, like a monorepo. `flare` is taken on crates.io by an astronomy library, so every crate uses the `flareapp` prefix, the same as the npm scope.

```
Cargo.toml              workspace root: shared settings, lints, dependency versions
crates/
  flareapp-otlp/        OTLP types, and their protobuf and JSON encoding.
  flareapp-core/        Config, Client, global init/flush/Guard, the worker thread
                        (batcher, exporter, retry), Transport trait, resource
                        detection. No HTTP client.
  flareapp-macros/      the #[flareapp::main] attribute                   (phase 6)
  flareapp/             What users install. Re-exports what applications need,
                        sets the default ureq transport, and turns on
                        integrations with features.
  -- later phases --
  flareapp-backtrace/   capture stack frames, resolve them, in-app detection  (phase 2)
  flareapp-panic/       the panic hook                                    (phase 2)
  flareapp-tracing/     the tracing layer: logs, spans, breadcrumbs       (phase 3, 4)
  flareapp-log/         the log crate bridge                              (phase 3)
  flareapp-anyhow/      anyhow support                                    (phase 5)
  flareapp-tower/       tower / axum middleware                           (phase 5)
  flareapp-reqwest/     traceparent for outgoing reqwest calls            (phase 5)
  flareapp-actix/       actix-web middleware                              (phase 7)
  flareapp-web/         request data and request span, shared by the
                        tower and actix middleware                        (phase 7)
  flareapp-sqlx/        sqlx pool with query spans and failed queries     (phase 8)
playgrounds/axum/       axum test app, publish = false
playgrounds/actix/      actix-web and sqlx test app, publish = false
```

**Who depends on whom:**

```
flareapp ──► flareapp-core ──► flareapp-otlp
   │               ▲
   └──► integrations (panic, tracing, …) ──┘
```

- Applications depend only on `flareapp`. Integrations depend on `flareapp-core`. The exceptions: `flareapp-panic`, `flareapp-anyhow` and `flareapp-actix` use `flareapp-backtrace` to capture the stack, as in Sentry, and `flareapp-tower` and `flareapp-actix` share their request handling through `flareapp-web`.
- `flareapp-core` exposes `Client` and `current()` for integrations. That is public API, so we keep it small.
- The Flare error report (phase 2) lives in `flareapp-core`, because it is Flare's own format, not OTLP.

**Shared settings.** The root `Cargo.toml` holds `[workspace.package]` (version, edition, MSRV, license), `[workspace.dependencies]` (every dependency version, once) and `[workspace.lints]`. Each crate takes them over with `workspace = true`. All crates share one version number.

**Features of `flareapp`:**
- default: `ureq`, `backtrace`, `panic`, `macros`, `dotenv`
- optional: `tracing` (also turns sqlx queries into spans), `log`, `tower`, `axum` (`tower` plus the route name), `actix`, `reqwest`, `sqlx-postgres`, `sqlx-mysql` and `sqlx-sqlite` (the sqlx pool of `flareapp-sqlx`, with `tracing`), `anyhow`, `host-details` (the host's IP address and the OS name and version)
- `panic`, `actix` and `anyhow` turn on `backtrace`. Their crates always capture stack traces with `flareapp-backtrace`, so `report_error` then sends stack traces too.
- later: `gzip`

### Framework detection

The tower middleware recognizes axum from the Rust type of the service it wraps (under `Router::layer`, an `axum::…` type) and adds `flare.framework.name: axum` to each request's scope and root span. No feature is needed. Flare's trace view reads the framework from the resource, so the middleware also calls `Client::set_framework` when the layer is created. The worker thread adds it to the resource of every batch that it sends after that. Only the first call counts, and `Config::framework(name, version)` wins. A running program cannot know the axum version, so the version stays empty.

The actix middleware always runs inside actix, so it sets `flare.framework.name: actix` without detection, on requests and on the resource. It reads the route with `match_pattern()`, which works before routing, and uses the handler type `actix_route`.

### Laravel Omega

The Flare team builds this client with Laravel Omega in mind: Taylor Otwell's Laravel for Rust, teased in October 2026 and not released yet. Its HTTP stack and job system are not public, so nothing here assumes them. What keeps the door open:

- A future `flareapp-omega` crate can build on core, the way `laravel-flare` builds on `flare-client-php`. Core's building blocks are public: `ScopeFutureExt` for per-request and per-job scopes, `EntryPoint` (`web`, `cli`, `queue`, with a handler type like `omega_controller`), `Scope::set_attribute`, `Config::framework`, `set_report_listener`, and the `job` and `command` span types.
- If Omega is built on tower or hyper, the tower middleware works with it as it is.
- The public API uses Flare's PHP names (`glow`, `report_error`, `report_message`, context), so it feels familiar to Laravel developers.

### Playground app

The playgrounds live in `playgrounds/axum/` and `playgrounds/actix/`, and are members of the workspace.

- **Why a separate crate.** As an `examples/` file, axum and tokio would become dev-dependencies of the SDK. As its own crate, they stay out of the SDK's dependency tree. This also matches `playgrounds/` in the JS repo.
- **Stack:** axum 0.8, tokio 1, `tracing-subscriber`, sqlx with an in-memory SQLite database, and `dotenvy` to read `FLARE_KEY` from a `.env` file. `.env` is git-ignored.
- **Run:** `cargo run -p axum-playground`, on port 3000.

Each route triggers one SDK feature, so we can check the result in Flare by hand:

| Route | Triggers | From phase |
|---|---|---|
| `GET /` | nothing; a health check | 1 |
| `GET /error` | `report_error` on a `Result` error with a cause chain | 2 |
| `GET /panic` | a panic inside a handler | 2 |
| `GET /message` | `report_message` and a glow | 2 |
| `GET /log` | `tracing` logs at every level | 3 |
| `GET /slow` | nested `#[instrument]` spans with a short sleep | 4 |
| `GET /users/{id}` | route parameters, `http.route`, sqlx query spans, user and context on the scope; an unknown user is reported as a message | 5 |
| `GET /outgoing` | outgoing HTTP call with `traceparent` | 5 |

The app grows with each phase. In phase 1 it only starts, calls `init` and flushes on shutdown.

The actix playground (phase 7) uses actix-web 4 and sqlx with an in-memory SQLite database. Run it with `cargo run -p actix-playground`, on port 3001.

| Route | Triggers |
|---|---|
| `GET /` | nothing; a health check |
| `GET /users/{id}` | two sqlx queries as query spans with `db.system.name`, the route, user and context on the scope; an unknown id reports a message |
| `GET /query-error` | a query on a missing table, a failed query span |
| `GET /error` | a handler error that becomes a 500, reported by the middleware |
| `GET /panic` | a panic inside a handler |

To check logs and traces without Flare, set `FLARE_ENDPOINT` to a local OpenTelemetry Collector with the `debug` exporter (OTLP/HTTP on port 4318). It prints every payload it receives, which also proves our output is real OTLP.

## 13. Lints and tooling

Configured once in the root `Cargo.toml` as `[workspace.lints]`. Every crate, the playground too, takes them over with `[lints] workspace = true`. Groups get `priority = -1`, so single lints override them. Everything is `warn` locally, and CI fails on warnings.

```toml
[workspace.package]
edition = "2024"
rust-version = "1.94"

[workspace.lints.rust]
missing_docs = "warn"
missing_debug_implementations = "warn"
unreachable_pub = "warn"
unsafe_code = "deny"
unused_qualifications = "warn"
rust_2018_idioms = { level = "warn", priority = -1 }

[workspace.lints.rustdoc]
missing_crate_level_docs = "warn"
unescaped_backticks = "warn"

[workspace.lints.clippy]
pedantic = { level = "warn", priority = -1 }
cargo = { level = "warn", priority = -1 }
must_use_candidate = "allow"
similar_names = "allow"
multiple_crate_versions = "allow"
unwrap_used = "warn"
expect_used = "warn"
panic = "warn"
todo = "warn"
unimplemented = "warn"
unreachable = "warn"
indexing_slicing = "warn"
string_slice = "warn"
exit = "warn"
dbg_macro = "warn"
print_stdout = "warn"
print_stderr = "warn"
allow_attributes = "warn"
allow_attributes_without_reason = "warn"
undocumented_unsafe_blocks = "warn"
map_err_ignore = "warn"
impl_trait_in_params = "warn"
redundant_clone = "warn"
needless_collect = "warn"
```

Why these:

- **`pedantic`**: production-ready idiom checks. Clippy lints its own code with it. We allow 2 noisy lints:
  - `must_use_candidate` fires on every getter.
  - `similar_names` gives false alarms on short names.
- **No-panic lints** (`unwrap_used`, `panic`, `indexing_slicing`, `string_slice`, …): an SDK must never crash the host app.
- **No output** (`print_stdout`, `print_stderr`, `dbg_macro`): a library must not write to the host's stdout or stderr.
- **`allow_attributes` + reason**: use `#[expect(lint, reason = "…")]` instead of `#[allow]`. `#[expect]` warns when it is no longer needed, so stale suppressions do not pile up.
- **`missing_docs`, `missing_debug_implementations`, `unreachable_pub`**: used by tokio, tracing and opentelemetry-rust.
- **Not used**:
  - `nursery`: unfinished lints, and some conflict with `unreachable_pub`. We only turn on two of them: `redundant_clone` and `needless_collect` find a copy or a list that the code does not need.
  - the full `restriction` group: the Clippy book advises against turning it on as a whole.

`clippy.toml`:

```toml
allow-unwrap-in-tests = true
allow-expect-in-tests = true
allow-panic-in-tests = true
allow-indexing-slicing-in-tests = true
allow-print-in-tests = true
allow-dbg-in-tests = true
avoid-breaking-exported-api = false   # set to true after 1.0
doc-valid-idents = ["Flare", "OTLP", ".."]
```

`rustfmt.toml`:

```toml
style_edition = "2024"
use_field_init_shorthand = true
use_try_shorthand = true
```

CI (`.github/workflows/ci.yml`) runs on every pull request and on pushes to `main`:

```sh
export CARGO_BUILD_WARNINGS=deny     # fail on warnings without breaking the build cache
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features --locked
cargo clippy --workspace --all-targets --locked
cargo clippy -p flareapp --all-targets --no-default-features --locked
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps --locked
cargo test --workspace --all-features --locked

# Every feature alone and every pair of features, per crate.
cargo hack clippy --workspace --exclude actix-playground --exclude axum-playground --feature-powerset --depth 2 --all-targets --locked
# Builds with Rust 1.94, the `rust-version` in Cargo.toml.
cargo hack check --workspace --exclude actix-playground --exclude axum-playground --rust-version --all-features --locked
```

The other checks only build a few feature sets. Code behind `#[cfg(feature = "…")]` can still break in a combination nobody built, like `tracing` without `backtrace`. The MSRV check proves that the `rust-version` we promise is true. It fails when we, or a dependency update, use something from a newer Rust.

## 14. Testing and docs

- **Fake transport** that records payloads, the same idea as PHP's `FakeSender`.
- **Snapshot tests** (`insta`) of the encoded JSON: OTLP logs and traces, and Flare error reports.
- **Spec check**: deserialize our JSON and decode our protobuf with `opentelemetry-proto`, so we know the output is valid OTLP. Both must give the same message.
- **Integration test** against a local HTTP server, for retries, `Retry-After` and flush.
- **Database tests** for `flareapp-sqlx` against real PostgreSQL and MySQL servers. They are ignored by default, so `cargo test` skips them. CI runs them in the `Database tests` job, with both servers as service containers. To run them locally, start the servers on ports that other projects do not use, and run the tests with their URLs:

  ```bash
  docker run -d --name flare-client-rust-postgres -p 127.0.0.1:55432:5432 -e POSTGRES_USER=flare -e POSTGRES_PASSWORD=flare -e POSTGRES_DB=shop postgres:18-alpine
  docker run -d --name flare-client-rust-mysql -p 127.0.0.1:53306:3306 -e MYSQL_ROOT_PASSWORD=flare -e MYSQL_USER=flare -e MYSQL_PASSWORD=flare -e MYSQL_DATABASE=shop mysql:8.4
  FLARE_TEST_POSTGRES_URL=postgres://flare:flare@127.0.0.1:55432/shop \
  FLARE_TEST_MYSQL_URL=mysql://flare:flare@127.0.0.1:53306/shop \
  cargo test -p flareapp-sqlx --all-features -- --include-ignored
  ```
- **Docs**:
  - `///` on every public item, with examples that compile as tests.
  - `//!` crate docs.
  - An `examples/` folder (plain binary, axum, `tracing`).
  - Inside the code, comments only where something is not obvious.

## 15. Phases

1. **Core** (`flareapp-otlp`, `flareapp-core`, `flareapp`): OTLP structs and encoder, config, client, worker, transport with retries, resource. Workspace setup and the playground skeleton. **Done.**
2. **Errors and panics** (`flareapp-core`, `flareapp-backtrace`, `flareapp-panic`): `report_error`, `report_message`, scope, glows, panic hook, stack traces, Flare error encoder. Playground: `/error`, `/panic`, `/message`. **Done.**
3. **Logs via `tracing`** (`flareapp-tracing`, `flareapp-log`): log records and breadcrumbs. The `log` bridge. Playground: `/log`. **Done.** Decisions: log sending is off until `send_logs(level)` (like PHP and JS); `error!` lines become reports only with `report_errors(true)`; the target is sent as `tracing.target` or `log.target`, and as the scope name of the log, which Flare shows as its target; a log gets the `flare.entry_point.*` attributes of its work (see the entry point row in the resource table), so Flare lists it under its route, command or job. Until the tower layer (phase 5) gives each request its own scope, breadcrumbs of all requests share the app-wide scope.
4. **Traces** (`flareapp-tracing`, `flareapp-core`): spans from `tracing`, sampling, limits, `traceparent`, error-to-span linking. Playground: `/slow`. **Done.** Decisions: tracing is off until `traces_sample_rate`; Flare's generic span types and `log` / `exception` span events; logs inside sent spans become span events.
5. **Integrations** (`flareapp-anyhow`, `flareapp-tower`, `flareapp-reqwest`): `anyhow`, tower/axum, `reqwest` propagation. Playground: switch to the tower layer, `/users/{id}`, `/outgoing`, `/anyhow`. **Done.** Decisions: the handler type is `axum_route`; reqwest support is its own crate on `reqwest-middleware`; `anyhow` reports send the whole context chain as the message. Axum is detected automatically. Request bodies are not captured yet.
6. **`#[flareapp::main]`** (`flareapp-macros`, `flareapp-core`): the macro (section 5.1), environment configuration in `Config::new()`, reporting errors returned from `main`. Playground: switch to `#[flareapp::main]`. **Done.** Decisions: code wins over environment variables; no `tracing` option; feature `macros` is on by default.
7. **actix and sqlx** (`flareapp-actix`, `flareapp-web`, `flareapp-tracing`): actix-web middleware, sqlx queries as spans. Playground: `playgrounds/actix`. **Done.** Decisions: the actix middleware reports handler errors that become a 5xx response, on by default (`report_server_errors(false)` turns it off), like Sentry's actix integration; their exception class comes from the `Debug` output, because `actix_web::Error` hides the type. The tower and actix middleware share `flareapp-web`, so the redaction list and attribute names live in one place. sqlx support reads sqlx's own query events, so it needs no sqlx dependency and works with sqlx 0.7 to 0.9; it is always on. `flareapp-actix` asks for actix-web 4.17 or newer: 4.17 is the last version that builds with Rust 1.88.
8. **sqlx pool** (`flareapp-sqlx`, `flareapp-tracing`): a wrapper around the sqlx 0.9 pool, so query spans name their database and show failed queries. Playground: the actix and axum playgrounds use it, and actix has `/query-error`. **Done.** Decisions: the wrapper needs a sqlx dependency, so the workspace MSRV is 1.94, the MSRV of sqlx 0.9; queries outside the wrapper still become spans from the log events of sqlx; query spans keep the SQL as their name, because Flare does not use the name.
9. **OpenTelemetry bridge** (`flareapp-opentelemetry`, `flareapp-core`): a span processor for the OpenTelemetry SDK. Apps and frameworks that use `tracing-opentelemetry` then send their spans to Flare. Laravel for Rust needs the bridge (phase 10). Apps without OpenTelemetry keep the spans of the `tracing` layer. **Done.**
   - `FlareSpanProcessor` implements the `SpanProcessor` trait of `opentelemetry_sdk` 0.33. Laravel for Rust 0.1.0 locks `opentelemetry_sdk` 0.33.1, and `opentelemetry-proto` already brings in the same version.
   - Flare joins the spans of one trace across requests, but Flare accepts only 15 trace requests a minute for each API key. The batch processor of OpenTelemetry sends spans as they end, so one trace takes many requests. So the bridge keeps each trace until every span that started in the trace has ended. Then the bridge sends the trace with `Client::send_trace`.
   - A child span can end after its root span. Laravel ends the span of a request when the request ends, but background tasks of the request still run in child spans. When a span is still open 2 seconds after the root span ended, the bridge sends the spans that ended. A span that ends later goes out in a later request: when the last open span of the trace ends, or 2 seconds after the late span ended. `FlareSpanProcessor::wait_for_open_spans` changes the time limit. The bridge checks the time limit when another span ends, and on a flush, so the bridge needs no thread of its own.
   - A span that starts after its trace went out also goes out, when its last open span ends. A flush still takes only the traces whose local root ended, so a trace that still runs stays together. A shutdown takes the ended spans of every trace, because no span ends after the shutdown.
   - `FlareSpanProcessor::enrich_spans` gets each span that ended. The callback can change the span, for example add attributes, and returns extra spans that go out with the span. The extra spans get the trace and the flags of the span.
   - The bridge converts each `SpanData` into the OTLP span of `flareapp-otlp`. The bridge sets the span flags like the `tracing` layer does. Bit 9 marks a parent from a `traceparent` header.
   - Each span keeps its instrumentation scope: the name, the version and the attributes of the library that recorded the span. `Span::scope` of `flareapp-otlp` holds the scope, and `None` means the scope of the Flare client, as for the spans of the `tracing` layer. The JSON and the protobuf encoder group the spans of a request by scope, into one `scopeSpans` entry for each scope. A trace with more than one scope still stays together in one request. A scope without a version goes out with an empty version. The schema URL of a scope is not sent.
   - The rules for `flare.span_type` and `flare.entry_point.*` move from `flareapp-tracing` into `flareapp-core`. The `tracing` layer and the bridge then share one copy of the rules.
   - `FlareSpanProcessor::scopes_mapped_by_flare` names the scopes that the Flare backend maps itself, like `laravel`. The spans of these scopes get no `flare.span_type`, `flare.entry_point.*` or `process.command`. They only lose a status message without the error status, as OpenTelemetry asks. The list is empty by default, so other OpenTelemetry apps keep the Flare rules.
   - `tracer_provider()` builds a tracer provider with the processor and the sampler `ParentBased(TraceIdRatio(traces_sample_rate))`, from `sampler()`. An app that builds its own provider adds `FlareSpanProcessor::new()`, and its own sampler decides. The bridge only sends sampled spans.
   - The bridge uses the limits of section 8: 1024 spans per trace, and 128 attributes and 128 events per span. A trace above the limit keeps its local root. While a span of the trace is open, the limit also counts the spans that went out already.
   - Span events stay as they are. Flare reads the events of `tracing-opentelemetry` itself, in `ProcessSpanEventAction` of the backend. An event with a `level` attribute becomes a log entry, and an `exception` event becomes an exception.
   - `force_flush` and `shutdown` of the processor call `Client::flush`. Laravel shuts the tracer provider down when the application stops, so Flare also sends its waiting logs and errors at that moment.
   - Log records and `exception` span events get their trace from the current OpenTelemetry span, with `opentelemetry::Context::current()`. Core has a hook for this, `SpanSource`, because without the bridge these ids come from the spans of the `tracing` layer. The processor sets the hook in `set_resource`, which the tracer provider calls when the provider is built with the processor. A processor that no provider uses changes nothing.
   - With a span source, the `tracing` layer makes no spans of its own, because two span pipelines send each trace twice. The layer still sends logs, breadcrumbs and error reports, and still reads the entry points of `tracing` spans.
   - A report becomes an `exception` event on the current OpenTelemetry span, with the same attributes as in the `tracing` layer. An unhandled report also marks the span as failed. Error reports get their `traceId` and `spanId` from the current OpenTelemetry span too, and `traceSampled` is the sampled flag of that span. A context with only the remote span of an incoming request is not sampled, because the Flare client does not send that span. Log records get the same flags.
   - OpenTelemetry types appear only in `flareapp-opentelemetry`, and in `flareapp` behind the feature `opentelemetry`, like the types of actix-web behind the feature `actix`. A new OpenTelemetry version is only a breaking change for apps that turn the feature on.
   - Tests use the fake transport. They cover whole traces, children that end after the root, late spans, a remote parent, sampling, the time limit, the scopes that Flare maps, and spans that `tracing-opentelemetry` makes.
   - Decisions: the bridge replaces the optional OpenTelemetry exporter of the old "Later" phase. Sentry has the same design: `sentry-opentelemetry` is a span processor next to the `tracing` layer of Sentry.
10. **Laravel for Rust** (`flareapp-laravel`, `flareapp`, `flareapp-core`, `flareapp-opentelemetry`, `flareapp-web`): a service provider that connects Flare to Laravel for Rust. Section 12 calls this framework Laravel Omega, and calls the crate `flareapp-omega`. The framework is `laravel-rust` 0.1.0 on crates.io, with the library name `laravel`. **Done.** The tests use the fake transport. Nobody tried the provider against a real Flare project yet.
    - The app adds the provider with `providers.add(flareapp::laravel::provider(flareapp::config!()))`. The documentation of Laravel uses providers for packages.
    - `flareapp::laravel::provider` gives the config the default transport of `flareapp`, and returns the `FlareServiceProvider` of `flareapp-laravel`. `flareapp-laravel` does not depend on `flareapp`, because `flareapp` depends on `flareapp-laravel` through the feature `laravel`. Cargo rejects that cycle, also when the feature is off.
    - The crate needs Rust 1.99, the MSRV of Laravel for Rust. The CI job for Rust 1.94 checks the features of `flareapp` one by one, without `laravel`. A Rust 1.99 toolchain checks `flareapp-laravel`.
    - Laravel turns on the features `preserve_order` and `arbitrary_precision` of `serde_json`, and `rustls-no-provider` of reqwest. In a build of the whole workspace, Cargo turns these features on for every crate. So the snapshot tests write their JSON with `test_support::snapshot_json`, which sorts the keys. The reqwest tests install a crypto provider, as a Laravel app does at startup. Every CI job that builds the whole workspace now builds Laravel for Rust too.
    - The crate turns on the `opentelemetry` feature of `laravel-rust`. Laravel propagates traces only through that feature. Without the feature, Laravel ignores an incoming `traceparent`, and outgoing calls and jobs carry no trace. The feature also renames the request span to its route, like `GET /users/{id}`.
    - Laravel sends spans down to the DEBUG level to the tracer provider. So the query, cache and Redis spans of Laravel reach Flare. The SQL in `db.query.text` has every literal replaced by `?`.
    - The provider starts the Flare client in its `register` hook, where the config of Laravel is final. Flare is off when `APP_ENV` is `testing`.
    - The settings come from the `Flare` config section, like the config of every other Laravel package. The section derives `Section` of Laravel, and reads `FLARE_KEY`, `FLARE_ENVIRONMENT`, `FLARE_TRACES_SAMPLE_RATE`, `FLARE_ENDPOINT` and `FLARE_DEBUG` from the `Env` of Laravel. So `.env` and the variables of the process apply. `.env.testing` only applies in the `testing` environment, where the provider does nothing. The `config` hook of the provider registers the section with `Config::discover`. An app changes the settings in a `with_config` callback, with `config.section_mut::<Flare>()`. A config file with `#[config::section]` only replaces the sections of Laravel itself.
    - A setting that the section sets wins over the same setting of the config from `flareapp::config!()`. A setting that the section leaves empty, or sets to a blank text, keeps the value of that config. `config!()` stays for the crate name, the version and the git hash, and for settings that need code, like `before_send`. `Config::default_environment` fills in `APP_ENV` when neither the section nor the config has an environment.
    - A variable with a value that does not parse, like `FLARE_DEBUG=maybe`, stops the app at startup, as Laravel does for its own sections. The rest of Flare ignores such a value and prints a debug message.
    - When `#[flareapp::main]` already started Flare, the section only changes `send_logs` and `report_queries`, because the Flare client already runs.
    - The provider starts the Flare client with `flareapp_core::init`, which installs no panic hook. Laravel installs its own panic hook before any provider runs. While Laravel catches a panic, the Laravel hook does not call the earlier hook. A Flare hook above the Laravel hook reports each caught panic a second time.
    - When `#[flareapp::main]` already started Flare, the provider uses that client. The macro starts Flare before Laravel, so the Flare panic hook sits below the Laravel hook. Flare then also reports the panics that Laravel does not catch, like a panic in a thread that the app starts. The macro is optional.
    - The `register` hook adds four parts:
      - the `tracing` layer, for logs only, with `app.logging().layer(..)`
      - the bridge, with `app.logging().tracer_provider(..)`
      - the reporter, with `app.errors().report_all(..)`
      - the middleware for the request details, with `app.middleware()`. The provider also adds the middleware for the request phases, with `app.middleware()`.
    - The provider calls `Client::set_framework("laravel", Some(laravel::VERSION))`.
    - The provider registers the command `flare:test` with `app.commands().add::<..>()`, also when Flare is off. The command shows whether a Flare key is set, and the endpoint and the environment of the `Flare` section. The command does not show an endpoint or an environment that the app set in code, on the config of the provider or with `#[flareapp::main]`. The command then shows the default endpoint, or the environment of Laravel. The command sends a test report with `Client::send_report`, then `Client::flush`. Without a client, or in the `testing` environment, the command says how to fix this and exits with status 1. The Flare client cannot see the HTTP answer of Flare: `flush` returns `true` also when Flare refused the data. So the command only knows that the Flare client sent the report, and tells the developer to look in Flare, or to use `FLARE_DEBUG=true`.
    - The reporter receives every failure: failed requests, jobs, scheduled tasks, workflows and calls of `laravel::report()`. The class is `type_name()`, the message is the whole chain of causes (`{error:#}`), and the place of the report is `location()`. When `RUST_BACKTRACE` or `RUST_LIB_BACKTRACE` is on, `Error::backtrace()` gives the stack trace of the error, and the report gets all its frames through `flareapp_backtrace::from_std_backtrace`, as in `flareapp-anyhow`. The reporter formats that stack trace with `{:#}`, so the frames have addresses, also in a stripped binary. Without that stack trace, the place is the only frame. An error without a place gets the frame `<unknown>`, as a log line without a file does. For a panic, the class is `Panic`, and the only frame is the place of the panic. The stack trace of a panic starts where Laravel caught the panic, so the reporter does not use that stack trace. The reporter reads that place from the text of the panic. The attribute `context.laravel` holds the values of `laravel::context::all()`, as in the PHP client.
    - Laravel also logs each failure on the target `laravel::errors`. The layer of the provider keeps `report_errors` off, so the layer does not report these lines a second time. The layer sends logs only with the `send_logs` setting of the `Flare` section, because logs use the Flare log quota. `FLARE_SEND_LOGS` or code sets `send_logs`.
    - Privacy, checked against the Laravel 0.1.2 source. The layer of the provider has a per-layer filter that keeps every span and drops three kinds of events. First, the content lines of Laravel: an event with a target `laravel` or `laravel::*` and a field `to`, `from`, `cc`, `bcc`, `subject`, `html` or `text`, like the `log` mailer preview. This is the `CONTENT_FIELDS` rule of `foundation/opentelemetry.rs` in Laravel. Second, the statement lines of sqlx (`sqlx::query`), which quote the SQL with its values. Laravel exports no lines of libraries for the same reason. The query spans of Laravel already carry the SQL with every literal replaced by `?`. Third, the summary line of each request: an event with the target `laravel::request` and the fields `status` and `duration_ms`. Laravel finds the line by the same target and fields for its console output. The line quotes the raw path, and the filter of a layer cannot read or rewrite the message. The request span already has the method, the route and the status. The layer does not apply the other rules of Laravel: the layer keeps every field of the other lines of Laravel, and keeps the lines of other libraries.
    - Reset tokens: on a route with a `token` parameter, the provider redacts the path segment of that parameter and the value of the `email` query parameter. The parameter can follow static text in the segment, like `t-{token}`, and the whole segment becomes `REDACTED`. The parameter rules follow `Segment::parse` and `Placeholder::parse` of Laravel. A `tracing` layer rewrites the request data and the entry fields when Laravel records `http.route`. The span processor rewrites `url.path`, `path`, `url.full` and `url.query` of the request span. The processor also replaces the raw path with the redacted path in the names of the span events, because Laravel names each span event after the message of the log line. An error that the app reports before the routing keeps the raw URL.
    - Scopes: Laravel runs each request without a Flare scope. So before this fix, the breadcrumbs and the glows of every request went to the app-wide scope, and each report showed the data of other requests. `flareapp_core::ScopeSource` lets an integration keep a scope per piece of work. A `tracing` layer of the provider stores a scope on each work span of Laravel (`request`, `command`, `job`, `scheduled_task`, `tick`, `workflow` and `step`). Breadcrumbs, glows and `configure_scope` go to the innermost work scope, unless a `with_scope` call runs. A report merges the app-wide scope, then the work scopes from the outermost, then the scopes of the thread.
    - Work spans: the layer that keeps the work scopes also reads the fields of each work span of Laravel. The command span (`command`), the scheduled task span (`task`) and the tick span (`tick`) have no `otel.kind` and no `flare.span_type`, so the layer adds `flare.span_type = "command"`, `otel.name` and `flare.framework.name` with the hidden `flareapp_tracing::set_entry_fields`. Reports and logs then get a `cli` entry point with the name as the handler identifier, and the handler type `laravel_command`. The job span gets `flare.framework.name`, so its entry point gets the handler type `laravel_job`. Core gives the command and job entry points of a framework the types `{framework}_command` and `{framework}_job`, as web entry points get `{framework}_route`. The request ID (`id` of the request span) goes to the scope as `laravel.request.id`. The Flare backend has no field for a request ID on reports yet. The fields of the job span go to the scope as the `laravel.job.*` attributes that the backend shows for PHP jobs: `laravel.job.uuid`, `laravel.job.name`, `laravel.job.queue.name`, `laravel.job.queue.connection_name` and `laravel.job.attempts`.
    - Queries: with a driver feature, like `database-postgres` (`laravel-postgres` in `flareapp`), the `boot` hook registers `laravel::db::listen`. The features are opt-in, because the `database` feature of Laravel changes defaults, like the store of feature flags, and does not build without a driver. The listener runs inside the query span, so `flareapp_core::add_query` puts the query in the work scope of the request or the job. The listener drops a query outside a work span, like the poll of a queue worker. The event has the type `query`, with `db.statement`, `laravel.db.connection` and `code.*`, the attributes of `mapQueriesToEvents` in the backend. The timeline of the backend shows `query` events as queries since the mapping `query: 'query'` in `timeline-events.ts`. Before that mapping, only `php_query` showed as a query. Bound values never go to Flare. Laravel 0.1.2 keeps the literal redaction of the query spans private, so `queries/literals.rs` applies the same rules. A scope keeps the last 100 queries, like the PHP client.
    - The reporter only receives the error, and Laravel sends every failure through one `Reporter`. So the reporter cannot see where the error came from. The reporter reads the call stack instead, like `AddExceptionHandledStatus` in laravel-flare. When `laravel::error::report` is on the stack, the app called `laravel::report()`, and the report is handled. Laravel also calls that function for a few errors that the framework recovers from itself. These reports count as handled too. The integration test passes in debug builds and in release builds with the default profile. A binary without symbols has no function names, for example a build with `strip = true`. Each report of such a binary is not handled. The integration test fails with `CARGO_PROFILE_RELEASE_STRIP=symbols`. The crate docs list this limit.
    - The middleware builds `RequestDetails` with `flareapp-web`: `url.full`, `server.address`, `server.port`, the redacted headers, the client IP address and the user agent. The host comes from `Request::origin`, which keeps the port. `Request::host` drops the port. `server.address` is the host without the port, and `server.port` is a number, as the OpenTelemetry conventions ask. A host without a port gets no `server.port`. The middleware adds the details to the OpenTelemetry span of the request, and stores them in the extensions of the `tracing` span of the request. The reporter runs in the error boundary of Laravel, outside the middleware of the app, but inside the request span. So the reporter reads the details from the request span. The span does not get `flare.framework.name`. Reports keep that attribute, and the resource names the framework through `Client::set_framework`.
    - The `tracing` span of a Laravel request has `url.path`, and gets `http.route` during the routing, but has no field for the full URL or the framework. So the middleware adds the redacted `url.full` and `flare.framework.name` to the entry fields that the `tracing` layer keeps on the span, with the hidden `flareapp_tracing::add_entry_fields`. Reports and logs in the request then get the full URL as the entry point value. When Laravel records the route, the entry point also gets the handler identifier `GET /users/{id}` and the handler type `laravel_route`, as for axum. The OpenTelemetry span of the request gets none of these values.
    - Request phases: laravel-flare sends the phases of a request as spans. Laravel for Rust has no hooks or events for these phases. So three middleware record times on the request span: the last global middleware, and the first and the last middleware of the `web` and `api` groups. The global middleware runs before the routing, and the group middleware runs after the routing. When the request span ends, `FlareSpanProcessor::enrich_spans` turns the times into child spans, and removes the times from the request span. The spans are `Global Middleware (before)`, `Routing`, `Middleware (before)` and `Response`, with the types `laravel_otel_global_before_middleware`, `laravel_otel_routing`, `laravel_otel_before_middleware` and `laravel_otel_response`. The phase spans have no scope, so they go out under the scope of the Flare client and get the Flare rules. The response span has no status code, because the request span of Laravel already has the status code. The backend does not count the status code of a `laravel_otel_response` span as a request, unlike a `php_response` span (`isRequestWithStatusCode` in `CalculateSpanStatisticsAction`). A route outside the groups only gets the global middleware and the response.
    - The phase spans are on since the Flare backend knows the new types: the constant `PHASE_SPANS` in `phases.rs` is `true`. With `PHASE_SPANS` set to `false`, the provider adds no phase middleware, so no times land on the request span.
    - Boot, registration and terminating get no span. Laravel boots once per process, not once per request, and has no terminate phase. The background tasks of a request already have their own spans. The dispatch of a job has no span, because Laravel has no hook for the dispatch. `docs/open-questions.md` asks the Laravel team for that span. A queued job already continues the trace of the request: Laravel stores the `traceparent` in the job.
    - The client does not map the spans of Laravel. The command span (`laravel::console`, with a `command` field) and the job span (`laravel::queue`, kind `consumer`, with the fields `job`, `id`, `queue`, `connection` and `attempt`) go to Flare as Laravel records them, with their `target` attribute. The Flare backend recognizes the spans of Laravel by their instrumentation scope, `laravel`, and maps them there: the type `command`, the handler types `laravel_command` and `laravel_job`, and the `laravel.job.*` attributes. A new mapping then needs no release of the client. The processor adds no `flare.span_type`, `flare.entry_point.*` or `process.command` to spans of the scope `laravel` (`FlareSpanProcessor::scopes_mapped_by_flare`). The client only adds data that Laravel does not record: the request details, the request phases, and the arguments of a command.
    - The generic rules of sections 8 and 9 do not apply to spans of the scope `laravel`. This includes the query, HTTP client, cache and Redis spans, so the backend types these spans too. Reports and logs keep their entry points, because the `tracing` layer reads the entry points from the fields of the `tracing` spans, not from span attributes.
    - The command span that starts the trace in the process gets `process.command_args`: the arguments of the process without the program, like `["posts:publish", "--force"]`. The PHP client sends the same shape. Laravel has no hook between the start of the command span and the command, so `enrich_spans` adds the arguments when the span ends. The scheduler starts the command of a task as a new process, with `--no-interaction` before the name of the command. So that command span gets the arguments of the new process, like `["--no-interaction", "posts:publish"]`, and the first argument is not always the name of the command. A command span inside another span of the same process, like a command that a test runs with `app.command(..)`, gets no arguments. The resource also has `process.command_args`, with the program, as OpenTelemetry asks.
    - The `scheduled_task` span waits for the type `scheduled_task` in the Flare backend. Until then, Flare lists a root `scheduled_task` span under Operations.
    - Answers to the questions of the plan:
      - The `Identify` service of Laravel is not public in the `laravel` crate. `request.user::<U>()` is public, so the app names its user type: `FlareServiceProvider::user(|user: &User| flareapp::User::new(..))`. A middleware in the `web` group loads the user after the session starts, and sets the user on the scope of the request. Laravel caches the user for the request, so the middleware shares the lookup with the app.
      - `tracing-opentelemetry` sends the target of each `tracing` span as the `target` attribute, and the place in the code as `code.*` attributes.
      - In a global middleware, the request span of Laravel is the current span. The `RequestSpan` extension of Laravel is not public.
    - Playground: `playgrounds/laravel`, an app that `laravel new --rust` made, with the Flare client added. It keeps the Inertia and React welcome page, and uses SQLite. The code follows the conventions of Laravel for Rust: models with relationships, factories, the query builder, validated input and resource handlers. `playgrounds/laravel/README.md` explains how to run it.
      - The library crate `app` configures the app in `src/app.rs`, and `src/main.rs` runs the app. The provider of Flare is registered there. Laravel finds the commands, seeders and config of an app in the crate `app`.
      - The web routes in `src/routes/web.rs` try an error, a reported error, a panic and logs. The web routes need an `APP_KEY` for their cookies. `/login/{user}` and `/logout` log a user in and out with the session guard, so the reports of the web routes show the user. `src/app.rs` turns on `FlareServiceProvider::user`.
      - `src/models` has the models `User`, `Product`, `Order` and `OrderItem`, with their relationships and factories. The model `Invoice` has no table, so each query of `Invoice` fails.
      - The routes in `src/routes/api.rs`, under `/api`, point at the handlers in `src/http/handlers`, one module for each resource. `users.rs` and `user_orders.rs` run one query, a query with a bound value, and two queries in one request. `unpaid_invoices.rs` runs the failing query.
      - The shop handlers, under `/api/shop`, make big traces, like the endpoints of a real shop: concurrent queries, N+1 query patterns, a slow report with a query for each product, cache reads, and a checkout. The N+1 patterns load a relationship for each model in a loop, the mistake that a real app makes. The checkout validates the cart with `Valid<T>`, charges the card at a fake payment provider in `charges.rs` with an outgoing request, stores the order in a transaction, dispatches two queued jobs, and starts a background task. The provider declines some charges and is down for others, so some checkouts fail.
      - `src/jobs` has the jobs of the checkout. The confirmation mail fails for every seventh order, so Flare gets a report of a failed job. The `database` driver of the queue and of the cache needs the tables of `laravel::queue::tables!()` and `laravel::cache::tables!()`, which the migrations create.
      - `src/http/handlers/queue.rs`, under `/api/queue`, dispatches one job, a job that fails on each of its three attempts, a delayed job, a chain of three jobs and a batch of five jobs. `shop:send-newsletter` dispatches a job for each customer with `queue::bulk`, so the trace of a command has job spans too.
      - `src/console` has the `import`, `shop:daily-report` and `shop:send-newsletter` commands as command functions, because Laravel only finds command functions, not command structs. The schedule runs `shop:daily-report` every minute.
      - `database/migrations` creates the tables with the schema builder, and `database/seeders/mod.rs` fills them with the factories on `migrate --seed`: 24 customers, 30 products and 120 orders. The factories insert each row with its own query, so the trace of the seeder has hundreds of query spans.
      - `traffic.sh` sends rounds of requests to the server, with random customers, orders and carts, and sometimes the slow report or an error.
      - The tests in `tests/` use `#[laravel::test]` with `app::testing`, on an in-memory SQLite database. Each test makes its own rows with the factories. The jobs run on the `sync` connection. The tests of the jobs and the commands run each job and each command directly, and the checkout tests fake the payment provider and the queue.
      - The playground has its own lints in `Cargo.toml`, because the app is not a library: the default lints of Rust and Clippy, as in a new Laravel app, and the workspace lints against panics and unsafe code.
    - Tests: one integration test builds an app with `Application::configure()` and the fake transport. The test covers a failed request, a call of `laravel::report()`, a panic, the request span, a query span and a command span with `process.command_args`. The test also checks the entry points of reports and logs in a request, a job and a command, that the spans of Laravel get no Flare attributes, and that no phase spans go out while `PHASE_SPANS` is off.
    - Docs: the crate docs explain the provider, the optional `#[flareapp::main]`, and the limits.
    - The asks for the Laravel team are in `docs/open-questions.md`.
    - Open:
      - The span types of `workflow`, `step` and `tick`.
      - The provider replaces the OTLP exporter of Laravel. An app that also exports its spans to another service needs a provider of its own, with `FlareSpanProcessor` next to the other exporter.
11. **Later**: gzip (once ingress confirms).

## 16. Open questions for the Flare backend

**Blocking for Rust errors to show up correctly:**

1. Add `rust` to the error `Language` enum. The client sends `flare.language.name: rust` on every signal, so a backend without it crashes the job.
2. Draw the generic `log` and `glow` events on the error page timeline. Spans and span events need no Rust types either: the client sends Flare's generic types (section 8), which flareapp.io PR #2969 added.

**Needed for the "fully OTLP" goal** (section 4.4):

3. Accept string 64-bit integers, omitted default fields, structured log bodies and `severityNumber: 0`.
4. Accept gzip request bodies.
5. Link errors to traces: accept `traceId` / `spanId` on `/v1/errors`. **Done.** The backend reads `traceId`, `spanId` and `traceSampled`, and the client sends them (section 4.3).
6. Later: accept errors as OTLP exception log records. Which endpoint, and what are the frame and cause attributes called?
7. Read `deployment.environment.name` next to `service.stage`.

**Other:**

8. The Cloudflare worker that validates traces and logs in production is not in the backend repo. Do its rules match the local Laravel validators?
9. Crate names: `flareapp` and `flareapp-*`? (Confirmed for `flareapp`.)

**Parked** (wanted eventually):

10. **Debug-file upload for Rust**, like the sourcemap upload for JS. Apps could then ship stripped binaries. The client already sends raw addresses, and the backend would resolve them and show code from uploaded sources. Needs DWARF, dSYM and PDB parsing on the backend.

## Sources

- OTLP spec and proto v1.11.1: <https://github.com/open-telemetry/opentelemetry-proto/blob/main/docs/specification.md>
- Exceptions on logs (semconv 1.44): <https://github.com/open-telemetry/semantic-conventions/blob/main/docs/exceptions/exceptions-logs.md>
- Structured stack trace issue: <https://github.com/open-telemetry/semantic-conventions/issues/4197>
- Log data model: <https://github.com/open-telemetry/opentelemetry-specification/blob/main/specification/logs/data-model.md>
- W3C Trace Context: <https://www.w3.org/TR/trace-context/>
- opentelemetry-rust status: <https://github.com/open-telemetry/opentelemetry-rust#project-status>
- Flare protocol docs: <https://flareapp.io/docs/protocol/errors/payload>, <https://flareapp.io/docs/protocol/traces/payload>, <https://flareapp.io/docs/protocol/logs/payload>
- Flare backend validators: `app/Domain/Error/Actions/ValidateRawReportAction.php`, `app/Domain/Monitoring/Actions/ValidateTraceIngressPayloadAction.php`, `app/Domain/Logging/Actions/ValidateLogIngressPayloadAction.php`
- `tracing-opentelemetry` special fields: <https://docs.rs/tracing-opentelemetry/0.34.0/tracing_opentelemetry/>
- Laravel for Rust 0.1.0: <https://crates.io/crates/laravel-rust/0.1.0>
- Sentry's span processor and propagator: <https://docs.rs/sentry-opentelemetry>
- laravel-flare finds handled errors from the call stack: `src/FlareMiddleware/AddExceptionHandledStatus.php` in <https://github.com/spatie/laravel-flare>
- Clippy lints: <https://rust-lang.github.io/rust-clippy/stable/index.html>
- Cargo `[lints]`: <https://doc.rust-lang.org/cargo/reference/manifest.html#the-lints-section>
