//! The core of the Flare client: the config, the client, and the worker thread that
//! sends data to Flare.
//!
//! Applications use the `flareapp` crate, which re-exports what they need from
//! here. Integrations, like the `tracing` integration, use this crate to send their
//! data through the global [`Client`].
//!
//! This crate has no HTTP client of its own. The config needs a [`Transport`]; the
//! `flareapp` crate sets its default one.

mod client;
mod config;
mod debug;
mod resource;
mod time;
mod transport;
mod worker;

#[cfg(test)]
mod test_support;

pub use client::{Client, Guard, current, flush, init};
pub use config::Config;
pub use transport::{Request, Response, Signal, Transport, TransportError};

/// The name this SDK reports as `telemetry.sdk.name` and in the OTLP scope.
const SDK_NAME: &str = "flareapp";

/// The version of the Flare crates. All crates in this workspace share it.
const SDK_VERSION: &str = env!("CARGO_PKG_VERSION");
