//! Records of the `log` crate inside a span of the `tracing` integration link to
//! that span.

use log::{Level, Log, Record};

use flareapp_core::test_support::{self, span_named};

#[test]
fn error_records_link_their_report_and_their_log_record_to_the_current_span() {
    let logger = flareapp_log::Logger::new()
        .send_logs(Level::Error)
        .report_errors(true);

    let transport = test_support::run_traced(
        flareapp_tracing::layer(),
        |config| config,
        || {
            let _checkout = tracing::info_span!("checkout").entered();
            logger.log(
                &Record::builder()
                    .level(Level::Error)
                    .target("my_app::checkout")
                    .args(format_args!("payment failed"))
                    .build(),
            );
        },
    );

    let spans = transport.spans();
    let checkout = span_named(&spans, "checkout");
    let report = &transport.bodies("/v1/errors")[0];
    let record = &transport.log_records()[0];
    assert_eq!(report["traceId"], checkout["traceId"]);
    assert_eq!(report["spanId"], checkout["spanId"]);
    assert_eq!(report["traceSampled"], true);
    assert_eq!(record["traceId"], checkout["traceId"]);
    assert_eq!(record["spanId"], checkout["spanId"]);
}
