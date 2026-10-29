//! Reports panics to Flare.
//!
//! [`install`] adds a panic hook. The hook sends the report and waits until it is
//! sent, because the process may end right after a panic, for example with
//! `panic = "abort"`. Then it calls the hook that was there before, so the normal
//! panic message still prints.

use std::any::Any;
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
    if flareapp_core::is_worker_thread() {
        return;
    }

    let Some(client) = flareapp_core::current() else {
        return;
    };

    let location = info.location().unwrap_or_else(|| Location::caller());
    let mut report = Report::new("Panic", panic_message(info.payload()), location);
    report.set_handled(false);
    report.set_frames(Box::new(flareapp_backtrace::capture(&client, location)));

    if let Some(name) = thread::current().name() {
        report.set_attribute("thread.name", name);
    }

    client.send_report_and_wait(report);
}

/// Returns the message of a panic. `panic!` with a message gives a `&str` or a
/// `String`; `std::panic::panic_any` can give any other type.
fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "Box<dyn Any>".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use serde_json::Value;

    use flareapp_core::{Config, Request, Response, Transport, TransportError};

    use super::*;

    #[derive(Debug, Clone, Default)]
    struct Recorder {
        requests: Arc<Mutex<Vec<Request>>>,
    }

    impl Transport for Recorder {
        fn send(&self, request: &Request) -> Result<Response, TransportError> {
            self.requests.lock().unwrap().push(request.clone());
            Ok(Response::new(201))
        }
    }

    #[test]
    fn reads_a_static_panic_message() {
        assert_eq!(panic_message(&"boom"), "boom");
    }

    #[test]
    fn reads_a_formatted_panic_message() {
        assert_eq!(panic_message(&"boom".to_owned()), "boom");
    }

    #[test]
    fn names_other_panic_payloads_by_their_type() {
        assert_eq!(panic_message(&42), "Box<dyn Any>");
    }

    /// Only one test may install the hook and start Flare, because both are global.
    #[test]
    fn sends_the_panic_report_before_the_thread_ends() {
        let recorder = Recorder::default();
        let _flare = flareapp_core::init(
            Config::new()
                .api_key("secret")
                .shutdown_timeout(Duration::from_secs(5))
                .transport(recorder.clone()),
        );
        install();

        let result = thread::Builder::new()
            .name("checkout".to_owned())
            .spawn(|| panic!("payment failed"))
            .unwrap()
            .join();

        assert!(result.is_err());
        let requests = recorder.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].url.ends_with("/v1/errors"));

        let report: Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(report["exceptionClass"], "Panic");
        assert_eq!(report["message"], "payment failed");
        assert_eq!(report["handled"], false);
        assert_eq!(report["attributes"]["thread.name"], "checkout");
        assert!(report["stacktrace"][0]["file"].is_string());
    }
}
