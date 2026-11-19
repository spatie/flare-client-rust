# Send Rust errors, logs and traces to Flare

This repository contains the Rust client for [Flare](https://flareapp.io). It sends errors, panics, logs and traces to Flare, and works with Rust 1.88 and newer.

## Installation

```toml
[dependencies]
flareapp = { git = "https://github.com/spatie/flare-client-rust" }
```

Set `FLARE_KEY` to the API key of your Flare project, in the environment or in a `.env` file. Without a key, Flare is disabled.

```rust
#[flareapp::main]
fn main() {
    // Flare reports panics, and errors that `main` returns.
}
```

Turn on a feature for each integration that you use: `tracing`, `log`, `tower`, `axum`, `actix`, `reqwest` or `anyhow`.

## Documentation

The crate documentation describes every feature and setting. To read it, run `cargo doc --open --all-features` in this repository. [`docs/design.md`](docs/design.md) describes the design.

## Testing

```bash
cargo test
```

## Contributing

Please see [CONTRIBUTING](https://github.com/spatie/.github/blob/main/CONTRIBUTING.md) for details.

## Security

If you discover any security related issues, please email support@flareapp.io instead of using the issue tracker.

## License

The MIT License (MIT). Please see [License File](LICENSE.md) for more information.
