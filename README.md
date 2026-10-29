# WIP: Do not use yet

See [`docs/design.md`](docs/design.md) for the design and the plan.

# Flare client for Rust

Report errors, logs and traces from Rust applications to [Flare](https://flareapp.io).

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

Flare reads these environment variables, so a `.env` file or your deployment can configure it:

| Variable | Meaning |
|---|---|
| `FLARE_KEY` | the API key of your project; without it, Flare is disabled |
| `FLARE_ENVIRONMENT` | like `production` or `staging` |
| `FLARE_TRACES_SAMPLE_RATE` | the share of traces to send, like `0.1`; tracing is off without it |
| `FLARE_ENDPOINT` | where to send data, if not to Flare |
| `FLARE_DEBUG` | `true` prints what Flare does |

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

### Release builds

Flare resolves stack traces in your application, so release builds need debug line info. Without it, frames have function names but no files or lines.

```toml
[profile.release]
debug = "line-tables-only"
```

## Logs: `tracing` and `log`

Rust has two logging libraries, and most applications end up with both:

- **`log`** is the original, from 2015. It is only an interface, like PSR-3 in PHP: libraries call `log::info!(…)`, and the application picks an implementation like `env_logger`. A log line is a level, a message and a target.
- **`tracing`** is newer, from the tokio team. Its events are log lines with typed fields, like `info!(order_id = 7, "order placed")`. It also has spans: a stretch of time with a start and an end, like "handling request 42". Spans tell you which log line belongs to which request in async code, and they are what traces are made of.

An application has both because each dependency picked one. axum and tower log with `tracing`; ureq and rustls log with `log`. `tracing-subscriber` turns `log` lines into `tracing` events by default, so a `tracing` application sees everything in one place.

Which Flare integration to use:

- **Your app uses `tracing`** (anything built on tokio, axum, actix or sqlx): use `flareapp-tracing`. It also gets your dependencies' `log` lines through that bridge, and it is the only way to send traces.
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
    .forward_to(env_logger)
    .send_logs(log::Level::Info)
    .install()?;
```

Both integrations work the same way:

- **Breadcrumbs** (on by default): log lines at INFO or above are kept, and the next error report shows them on its timeline.
- **Logs** (off by default): `send_logs(level)` sends log lines to Flare. Logs use your Flare log quota.
- **Error reports** (off by default): `report_errors(true)` also reports every `error!` line as an error.

## Web apps (`tower`, `axum`, `reqwest`)

```rust
let app = Router::new()
    .route("/users/{id}", get(show_user))
    .layer(flareapp::tower::layer());
```

The middleware (feature `tower`, or `axum` to also get route names like `GET /users/{id}`) gives each request:

- **Its own scope**: the user, context and breadcrumbs of one request stay with that request, and error reports get the request data. Sensitive headers are redacted.
- **A `web` entry point**, and `flare.framework.name: axum` when it runs inside axum.
- **A root span** when tracing is on, which continues an incoming `traceparent`.

Outgoing reqwest calls continue the trace with `reqwest-middleware` (feature `reqwest`):

```rust
let client = reqwest_middleware::ClientBuilder::new(reqwest::Client::new())
    .with(flareapp::reqwest::TracePropagation)
    .build();
```

## `anyhow` errors

`anyhow::Error` doesn't implement `std::error::Error`, so use `flareapp::anyhow::report(&error)` (feature `anyhow`). It sends the whole context chain as the message, and the stack trace `anyhow` captured, when `RUST_BACKTRACE` or `RUST_LIB_BACKTRACE` is set.

## Development

```sh
cargo test                       # run the tests
cargo clippy --all-targets       # lint
cargo run -p axum-playground     # run the test app on http://127.0.0.1:3000
```

CI runs formatting, clippy, docs and tests on every pull request, and fails on warnings. See `.github/workflows/ci.yml` for the exact commands.

The playground reads `FLARE_KEY` and `FLARE_ENDPOINT` from `playgrounds/axum/.env`.
Copy `playgrounds/axum/.env.example` to get started.
