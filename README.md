# Flare client for Rust

Report errors, logs and traces from Rust applications to [Flare](https://flareapp.io).

The client needs Rust 1.88 or newer.

## Usage

```rust
use flareapp::{Level, User};
use serde_json::json;

#[flareapp::main]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    flareapp::configure_scope(|scope| scope.set_user(User::new("42").email("ada@example.com")));
    flareapp::glow("cart updated", Level::Info, json!({ "items": 3 }));

    if let Err(error) = std::fs::read_to_string("orders.csv") {
        flareapp::report_error(&error);
    }

    // Panics are reported, and so is an error that `main` returns.
    Ok(())
}
```

`#[flareapp::main]` starts Flare and keeps it running until `main` ends. It works together with `#[tokio::main]`.

### Configuration

Flare reads these environment variables, so your deployment can configure it. It also reads them from the `.env` file in the current folder or a parent folder, so you don't need the `dotenvy` crate. An environment variable wins over the `.env` file. Flare doesn't add the `.env` values to the environment of your app. To skip the `.env` file, turn off the `dotenv` feature.

| Variable | Meaning |
|---|---|
| `FLARE_KEY` | the API key of your project; without it, Flare is disabled |
| `FLARE_ENVIRONMENT` | like `production` or `staging` |
| `FLARE_TRACES_SAMPLE_RATE` | the share of traces to send, like `0.1`; tracing is off without it |
| `FLARE_ENDPOINT` | where to send data, if not to Flare |
| `FLARE_DEBUG` | `true` or `1` prints what Flare does to stderr |
| `OTEL_EXPORTER_OTLP_PROTOCOL` | `http/json` sends logs and traces as OTLP/JSON instead of protobuf |

Settings in code win over these variables:

```rust
fn flare_config() -> flareapp::Config {
    flareapp::config!().before_send(|report| report.exception_class() != "my_app::NotFound")
}

#[flareapp::main(config = flare_config, environment = "production", traces_sample_rate = 0.1)]
fn main() {}
```

Without the macro, start Flare yourself and keep the guard in a named variable. `let _ = flareapp::init(…)` drops it right away and stops Flare:

```rust
let _flare = flareapp::init(flareapp::config!());
```

### Git commit

Flare shows the git commit of your app. It comes from:

- **Your CI**: `flareapp::config!()` reads the commit while your app compiles, from `FLARE_GIT_HASH`, or from `GITHUB_SHA`, `CI_COMMIT_SHA`, `CIRCLE_SHA1` or `BITBUCKET_COMMIT`. This needs no setup.
- **Your machine**: without such a variable, Flare runs `git` in the folder of your `Cargo.toml` when it starts. It reads the commit, the branch and the newest tag. This only works where the source is, so not on most production servers.

A Docker build doesn't see the CI variables. Pass the commit in, and add `ARG FLARE_GIT_HASH` before `cargo build` in your `Dockerfile`:

```sh
docker build --build-arg FLARE_GIT_HASH=$(git rev-parse HEAD) .
```

### Host details

Flare always sends the host name, the CPU architecture and the OS type, like `linux`. The `host-details` feature also sends:

- **The host's IP address**: the address of the network interface that the default route uses, like `10.0.3.17`.
- **The OS name and version**, like `Ubuntu` and `24.04`.

```sh
cargo add flareapp --features host-details
```

### Release builds

Flare resolves stack traces in your application, so release builds need debug info. Without it, frames have function names but no files or lines.

```toml
[profile.release]
debug = "limited"
```

`"line-tables-only"` gives smaller binaries, but function names then lose their module, like `create` instead of `my_app::orders::OrderService::create`.

## Logs: `tracing` and `log`

Which Flare integration to use:

- **Your app uses `tracing`** (anything built on tokio, axum, actix or sqlx): use `flareapp-tracing`. It also gets the `log` lines of your dependencies, because `.init()` of `tracing-subscriber` turns them into `tracing` events. It is the only way to send traces.
- **Your app only uses `log`**, for example a small CLI tool with `env_logger`: use `flareapp-log`.

With `tracing` (feature `tracing`):

```rust
use tracing_subscriber::prelude::*;

tracing_subscriber::registry()
    .with(tracing_subscriber::fmt::layer())
    .with(flareapp::tracing::layer().send_logs(tracing::Level::INFO))
    .init();
```

With `log` (feature `log`), wrapping your existing logger:

```rust
flareapp::log::Logger::new()
    .forward_to(env_logger::Builder::from_default_env().build())
    .send_logs(log::Level::Info)
    .install()?;
```

Both integrations work the same way:

- **Breadcrumbs** (on by default): log lines at INFO or above are kept, and the next error report shows them on its timeline.
- **Logs** (off by default): `send_logs(level)` sends log lines to Flare. Logs use your Flare log quota.
- **Error reports** (off by default): `report_errors(true)` also reports every `error!` line as an error.

With `tracing`, only spans at INFO or above become part of a trace. The DEBUG spans of dependencies, like the `request` span of `tower-http`, stay out. Use `spans(tracing::Level::DEBUG)` to send them too.

## Web apps (`tower`, `axum`, `reqwest`)

```rust
let app = Router::new()
    .route("/users/{id}", get(show_user))
    .layer(flareapp::tower::layer());
```

The middleware (feature `tower`, or `axum` to also get route names like `GET /users/{id}`) gives each request:

- **Its own scope**: the user, context and breadcrumbs of one request stay with that request, and error reports get the request data. Sensitive headers are redacted.
- **A `web` entry point** with the route, like `GET /users/{id}`, or the method and path without a route, and `flare.framework.name: axum` when it runs inside axum.
- **A root span** when tracing is on, which continues an incoming `traceparent`.
- **Client data** on the scope and the root span: the user agent, the request headers, and the IP address of the client as `client.address`. axum only knows the IP address when you serve with `app.into_make_service_with_connect_info::<SocketAddr>()`. Turn the IP address off with `Config::censor_client_ips(true)`.

Outgoing reqwest calls continue the trace with `reqwest-middleware` (feature `reqwest`):

```rust
let client = reqwest_middleware::ClientBuilder::new(reqwest::Client::new())
    .with(flareapp::reqwest::TracePropagation)
    .build();
```

## actix-web

```rust
HttpServer::new(|| {
    App::new()
        .wrap(flareapp::actix::middleware())
        .route("/users/{id}", web::get().to(show_user))
})
```

The middleware (feature `actix`) gives each request the same as the tower middleware: its own scope, a `web` entry point with the route like `GET /users/{id}`, `flare.framework.name: actix`, client data, and a root span when tracing is on. The IP address is the address of the connection, so behind a proxy it is the address of the proxy.

It also **reports server errors**: when a handler returns an error that becomes a 5xx response, Flare gets a report with the request data. Turn it off with `flareapp::actix::middleware().report_server_errors(false)`.

`#[flareapp::main]` works together with `#[actix_web::main]`.

## Entry points: requests, jobs and commands

Flare files every error, log line and trace under the work that started it. The `tracing` layer reads it from your spans, so there's no Flare code to write. Flare uses the closest of these spans:

| Span | Entry point | Listed as |
|---|---|---|
| `otel.kind = "server"`, like the tower and actix request span | `web` | `GET /users/{id}`, or `GET /users/7` without a route |
| `otel.kind = "consumer"` | `queue` | the span name, with `messaging.destination.name` as the value |
| `flare.span_type = "command"` | `cli` | the span name |
| none | `cli` | the executable name, with the command line as the value |

`otel.kind` can be in any case: `server`, `SERVER` and `Server` all work. A `server` span with neither `url.full` nor `url.path`, like a gRPC span with only `rpc.*` fields, is not a web entry point. Flare then uses the next source.

The full order is:

1. The innermost nested scope that has an entry point. You get one with `flareapp::with_scope`, or with `with_flare_scope` on a future. The tower and actix middleware use this for each request.
2. The closest span in the table.
3. The app-wide scope, set with `configure_scope`.
4. The command line of the process.

A `cli` entry point gets the handler type `rust_command` when the app sets the handler identifier, and `rust_binary` when the identifier defaults to the executable name.

```rust
#[tracing::instrument(skip_all, fields(flare.span_type = "command"))]
fn import(args: ImportArgs) { /* errors and logs are filed under `import` */ }

#[tracing::instrument(
    parent = None,
    skip_all,
    fields(otel.kind = "consumer", messaging.destination.name = "orders"),
)]
async fn handle_order_message(delivery: Delivery) { /* filed under `handle_order_message` */ }
```

A command span is also a `command` in the trace, with its name as the `process.command` that Flare groups commands on. Entry points also work when traces aren't sampled.

Without the `tracing` layer, set the entry point on the app-wide scope:

```rust
flareapp::configure_scope(|scope| {
    scope.set_entry_point(flareapp::EntryPoint::current_process().handler_identifier("import"));
});
```

A span beats the app-wide scope. A `worker` command that names itself this way still files each job (a `consumer` span) under the job. To beat the spans, set the entry point on a nested scope with `flareapp::with_scope`.

## sqlx

With the `tracing` integration, every sqlx query becomes a `query` span in the trace, with its SQL and the number of rows it returned. sqlx needs no extra setup.

sqlx logs each query as a DEBUG event, so the event must get past your filters. A filter on the whole subscriber drops it. Put the filter on your log output only:

```rust
tracing_subscriber::registry()
    .with(tracing_subscriber::fmt::layer().with_filter(LevelFilter::INFO))
    .with(flareapp::tracing::layer())
    .init();
```

Or allow the queries in the filter, like `RUST_LOG=info,sqlx::query=debug`. Then your log output also shows every query.

## `anyhow` errors

`anyhow::Error` doesn't implement `std::error::Error`, so use `flareapp::anyhow::report(&error)` (feature `anyhow`). It sends the whole context chain as the message, and the stack trace `anyhow` captured, when `RUST_BACKTRACE` or `RUST_LIB_BACKTRACE` is set.

## Development

See [`docs/design.md`](docs/design.md) for the design and the plan.

```sh
cargo test                       # run the tests
cargo clippy --all-targets       # lint
cargo run -p axum-playground     # run the axum and sqlx test app on http://127.0.0.1:3000
cargo run -p actix-playground    # run the actix and sqlx test app on http://127.0.0.1:3001
./playgrounds/pipeline/run.sh    # upload debug files, then send errors, logs and traces from a stripped binary
```

CI runs formatting, clippy, docs and tests on every pull request, and fails on warnings. See `.github/workflows/ci.yml` for the exact commands.

Each playground reads `FLARE_KEY` and `FLARE_ENDPOINT` from the `.env` file in its folder, like `playgrounds/axum/.env`.
Copy the `.env.example` next to it to get started.
