# Flare client for Rust

Report errors, logs and traces from Rust applications to [Flare](https://flareapp.io).

> Work in progress. See [`docs/design.md`](docs/design.md) for the design and the plan.

## Usage

```rust
fn main() {
    // Reads the API key from the `FLARE_KEY` environment variable.
    let _flare = flareapp::init(flareapp::config!().environment("production"));

    // Your application runs here.
}
```

## Development

```sh
cargo test                       # run the tests
cargo clippy --all-targets       # lint
cargo run -p axum-playground     # run the test app on http://127.0.0.1:3000
```

The playground reads `FLARE_KEY` and `FLARE_ENDPOINT` from `playgrounds/axum/.env`.
Copy `playgrounds/axum/.env.example` to get started.
