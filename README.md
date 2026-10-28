# Flare client for Rust

Report errors, logs and traces from Rust applications to [Flare](https://flareapp.io).

> Work in progress. See [`docs/design.md`](docs/design.md) for the design and the plan.

## Usage

```rust
use flareapp::{Level, User};
use serde_json::json;

fn main() {
    // Reads the API key from the `FLARE_KEY` environment variable.
    let _flare = flareapp::init(flareapp::config!().environment("production"));

    flareapp::configure_scope(|scope| scope.set_user(User::new("42").email("ada@example.com")));
    flareapp::glow("cart updated", Level::Info, json!({ "items": 3 }));

    if let Err(error) = std::fs::read_to_string("orders.csv") {
        flareapp::report_error(&error);
    }

    // Panics are reported too.
}
```

Keep the guard in a named variable like `_flare`. `let _ = flareapp::init(…)` drops it right away and stops Flare.

### Release builds

Flare resolves stack traces in your application, so release builds need debug line info. Without it, frames have function names but no files or lines.

```toml
[profile.release]
debug = "line-tables-only"
```

## Logs: `tracing` and `log`

> The integrations below arrive in the next phase.

Rust has two logging libraries, and most applications end up with both:

- **`log`** is the original, from 2015. It is only an interface, like PSR-3 in PHP: libraries call `log::info!(…)`, and the application picks an implementation like `env_logger`. A log line is a level, a message and a target.
- **`tracing`** is newer, from the tokio team. Its events are log lines with typed fields, like `info!(order_id = 7, "order placed")`. It also has spans: a stretch of time with a start and an end, like "handling request 42". Spans tell you which log line belongs to which request in async code, and they are what traces are made of.

An application has both because each dependency picked one. axum and tower log with `tracing`; ureq and rustls log with `log`. `tracing-subscriber` turns `log` lines into `tracing` events by default, so a `tracing` application sees everything in one place.

Which Flare integration to use:

- **Your app uses `tracing`** (anything built on tokio, axum, actix or sqlx): use `flareapp-tracing`. It also gets your dependencies' `log` lines through that bridge, and it is the only way to send traces.
- **Your app only uses `log`**, for example a small CLI tool with `env_logger`: use `flareapp-log`.

## Development

```sh
cargo test                       # run the tests
cargo clippy --all-targets       # lint
cargo run -p axum-playground     # run the test app on http://127.0.0.1:3000
```

The playground reads `FLARE_KEY` and `FLARE_ENDPOINT` from `playgrounds/axum/.env`.
Copy `playgrounds/axum/.env.example` to get started.
