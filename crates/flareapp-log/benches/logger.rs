//! Measures the work that the Flare logger does on the app thread for each
//! `log` record.
//!
//! Run the benchmarks with `cargo bench -p flareapp-log`. To measure a change,
//! save the numbers before the change with
//! `cargo bench -p flareapp-log -- --save-baseline before`. Then make the change
//! and run `cargo bench -p flareapp-log -- --baseline before`.
//!
//! The Flare client sends to a transport that drops each request, so no request
//! goes over the network.

use criterion::{Criterion, criterion_group, criterion_main};
use log::{Level, Log, Record};

use flareapp_core::Config;
use flareapp_core::test_support::DiscardTransport;
use flareapp_log::Logger;

/// An INFO record with `send_logs` on. The record becomes an OTLP log record and
/// a breadcrumb.
fn send_logs(criterion: &mut Criterion) {
    let _flare = flareapp_core::init(Config::new().api_key("bench").transport(DiscardTransport));
    let logger = Logger::new().send_logs(Level::Info);

    criterion.bench_function("log/send_logs", |bencher| {
        bencher.iter(|| {
            logger.log(
                &Record::builder()
                    .args(format_args!("order {} placed", 7))
                    .level(Level::Info)
                    .target("shop::checkout")
                    .module_path_static(Some("shop::checkout"))
                    .file_static(Some("src/checkout.rs"))
                    .line(Some(42))
                    .build(),
            );
        });
    });
}

criterion_group!(benches, send_logs);
criterion_main!(benches);
