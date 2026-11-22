//! Reports panics to Flare.
//!
//! [`install`] adds a panic hook. The hook sends the report and waits until it is
//! sent, because the process may end right after a panic, for example with
//! `panic = "abort"`. Then it calls the hook that was there before, so the normal
//! panic message still prints.

use std::panic::{self, Location, PanicHookInfo};
use std::sync::Once;
use std::thread;

use flareapp_core::Report;

/// Installs the panic hook. Calling it more than once has no effect.
pub fn install() {
    static INSTALLED: Once = Once::new();

    INSTALLED.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            report_panic(info);
            previous(info);
        }));
    });
}

fn report_panic(info: &PanicHookInfo<'_>) {
    // Waiting for the worker from the worker itself would hang.
    let Some(client) = flareapp_core::active_client() else {
        return;
    };

    let location = info.location().unwrap_or_else(|| Location::caller());
    // The default panic hook prints the same text for a payload that is not text.
    let message = info.payload_as_str().unwrap_or("Box<dyn Any>");
    let mut report = Report::new("Panic", message, location);
    report.set_handled(false);
    report.set_frames(flareapp_backtrace::capture_panic(&client));

    if let Some(name) = thread::current().name() {
        report.set_attribute("thread.name", name);
    }

    client.send_report_and_wait(report);
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use flareapp_core::test_support;

    use super::*;

    /// Only one test may install the hook and start Flare, because both are global.
    #[test]
    fn sends_the_panic_report_before_the_thread_ends() {
        let mut result = None;
        let transport = test_support::run(
            |config| config.shutdown_timeout(Duration::from_secs(5)),
            || {
                install();

                result = Some(
                    thread::Builder::new()
                        .name("checkout".to_owned())
                        .spawn(|| panic!("payment failed"))
                        .unwrap()
                        .join(),
                );
            },
        );

        assert!(result.unwrap().is_err());
        let requests = transport.requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].url.ends_with("/v1/errors"));

        let report = &transport.bodies("/v1/errors")[0];
        assert_eq!(report["exceptionClass"], "Panic");
        assert_eq!(report["message"], "payment failed");
        assert_eq!(report["handled"], false);
        assert_eq!(report["attributes"]["thread.name"], "checkout");
        assert!(report["stacktrace"][0]["file"].is_string());
    }
}
