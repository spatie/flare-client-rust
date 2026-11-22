//! Measures the work that a stack trace capture does on the app thread, for each
//! error report with a stack trace.
//!
//! Run the benchmark with `cargo bench -p flareapp-backtrace`. To measure a
//! change, save the numbers before the change with
//! `cargo bench -p flareapp-backtrace -- --save-baseline before`. Then make the
//! change and run `cargo bench -p flareapp-backtrace -- --baseline before`.

use criterion::{Criterion, criterion_group, criterion_main};

use flareapp_core::Config;
use flareapp_core::test_support::DiscardTransport;

/// One capture of the stack trace, with one app crate in the config.
fn capture(criterion: &mut Criterion) {
    let _flare = flareapp_core::init(
        Config::new()
            .api_key("bench")
            .transport(DiscardTransport)
            .app_crate("shop"),
    );
    let Some(client) = flareapp_core::current() else {
        return;
    };

    criterion.bench_function("capture", |bencher| {
        bencher.iter(|| flareapp_backtrace::capture(&client));
    });
}

criterion_group!(benches, capture);
criterion_main!(benches);
