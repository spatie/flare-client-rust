//! The core of the Flare client: the config, the client, and the worker thread that
//! sends data to Flare.
//!
//! Applications use the `flareapp` crate, which re-exports what they need from
//! here. Integrations, like the `tracing` integration, use this crate to send their
//! data through the global [`Client`].
//!
//! This crate has no HTTP client of its own. The config needs a [`Transport`]. The
//! `flareapp` crate sets a default transport.

mod client;
mod config;
mod debug;
mod dotenv;
mod entry_point;
mod level;
mod log_line;
mod process;
mod report;
mod resource;
mod scope;
mod source_path;
mod span_rules;
mod span_source;
mod time;
mod transport;
mod worker;

/// Test helpers for the integration crates. Not part of the public API.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod test_support;

pub use client::{
    Client, Guard, QueuedReport, StartError, active_client, current, flush, init, is_worker_thread,
    set_report_listener,
};
#[doc(hidden)]
pub use config::DEFAULT_ENDPOINT;
pub use config::{Config, OtlpProtocol};
pub use entry_point::EntryPoint;
#[doc(hidden)]
pub use entry_point::{
    SpanEntryPoint, WebRequest, current_span_entry_point, resolve_entry_point, web_entry_point,
};
pub use level::Level;
pub use log_line::{LogLine, LoggedError, Targets, TraceContext};
#[doc(hidden)]
pub use process::executable_name;
pub use process::{command_args, command_line};
pub use report::{
    DebugImage, Frame, PreviousError, Report, ReportId, ReportableError, ResolveFrames, StackTrace,
    erased_exception_class,
};
#[doc(hidden)]
pub use scope::{ChangeScope, ReadScope, ScopeSource, set_scope_source, with_nested_entry_point};
pub use scope::{
    Scope, ScopeFutureExt, User, WithScope, add_log_breadcrumb, add_query, configure_scope, glow,
    with_scope,
};
#[doc(hidden)]
pub use source_path::{
    file_crate_name, is_application_file, is_dependency, is_flare_crate, workspace_root,
};
#[doc(hidden)]
pub use span_rules::{
    EntryFields, MAX_ATTRIBUTES, MAX_EVENTS, MAX_SPANS_PER_TRACE,
    clear_status_message_unless_error, finish_span, is_local_root, parse_kind, sampled_span_flags,
    set_span_attribute,
};
#[doc(hidden)]
pub use span_source::{
    SpanSource, current_trace, set_layer_span_source, set_span_source, span_source,
};
pub use transport::{Request, Response, Signal, Transport, TransportError};

/// The name this SDK reports as `telemetry.sdk.name` and in the OTLP scope.
const SDK_NAME: &str = "flareapp";

/// The version of the Flare crates. All crates in this workspace share it.
const SDK_VERSION: &str = env!("CARGO_PKG_VERSION");
