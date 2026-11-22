//! A small invoice job to test the whole Flare pipeline on a stripped binary.
//!
//! `run.sh` builds this job, uploads its debug file to Flare, and then runs a
//! stripped copy of the binary. The job sends one trace, logs, and three error
//! reports: a handled error, an `anyhow` error and a panic. The stripped binary
//! has no symbols, so Flare can show the functions, files and lines of the stack
//! traces only when Flare finds the uploaded debug file.
//!
//! Some functions have `#[inline(never)]`. A release build can inline a small
//! function into its caller, and then the function has no frame of its own in a
//! stack trace. The attribute keeps that frame, so Flare can show the function.

use std::error::Error;
use std::fmt;
use std::thread;
use std::time::Duration;

use anyhow::Context;
use serde_json::json;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::prelude::*;

use flareapp::{EntryPoint, Level, ReportId, User};

#[flareapp::main(traces_sample_rate = 1.0)]
fn main() -> Result<(), Box<dyn Error>> {
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(LevelFilter::INFO))
        .with(flareapp::tracing::layer().send_logs(tracing::Level::INFO))
        .init();

    flareapp::configure_scope(|scope| {
        scope.set_entry_point(EntryPoint::cli("pipeline-playground invoices"));
        scope.set_user(
            User::new("42")
                .email("ada@example.com")
                .name("Ada Lovelace"),
        );
    });

    run_invoices();
    panic_on_worker_thread();

    // When `main` ends, `#[flareapp::main]` sends queued data before the process exits.
    Ok(())
}

/// Creates the invoices of three customers in one trace. The customer in Narnia
/// has no tax rate. The job reports this as a handled error.
#[tracing::instrument]
fn run_invoices() {
    tracing::info!(customers = CUSTOMERS.len(), "invoice run started");
    flareapp::glow(
        "invoice run started",
        Level::Info,
        json!({ "customers": CUSTOMERS.len() }),
    );

    for customer in &CUSTOMERS {
        match create_invoice(customer) {
            Ok(total) => tracing::info!(customer.name, total, "invoice created"),
            Err(error) => {
                let id = flareapp::report_error_with(&error, |report| {
                    report.set_context("customer", json!({ "name": customer.name }));
                });
                tracing::error!(customer.name, report = display_id(id), "invoice failed");
            }
        }
    }

    if let Err(error) = load_template() {
        let id = flareapp::anyhow::report(&error);
        tracing::warn!(
            report = display_id(id),
            "used the default template: {error:#}"
        );
    }

    tracing::info!("invoice run finished");
}

/// One customer to bill.
#[derive(Debug, Clone)]
struct Customer {
    name: &'static str,
    country: &'static str,
    amount: f64,
}

const CUSTOMERS: [Customer; 3] = [
    Customer {
        name: "Acme",
        country: "BE",
        amount: 120.0,
    },
    Customer {
        name: "Globex",
        country: "NL",
        amount: 80.0,
    },
    Customer {
        name: "Mr. Tumnus",
        country: "Narnia",
        amount: 15.0,
    },
];

/// Returns the total of the invoice, with tax. Fails when the country of the
/// customer has no tax rate.
#[tracing::instrument(fields(customer = customer.name))]
#[inline(never)]
fn create_invoice(customer: &Customer) -> Result<f64, InvoiceError> {
    thread::sleep(Duration::from_millis(15));
    let rate = tax_rate(customer.country)?;
    send_email(customer);

    Ok(customer.amount * (1.0 + rate))
}

/// Returns the tax rate of a country, like `0.21` for Belgium. The query span
/// stands in for a real database query.
#[tracing::instrument]
#[inline(never)]
fn tax_rate(country: &str) -> Result<f64, InvoiceError> {
    let query = tracing::info_span!(
        "Query - select tax rate",
        db.statement = "select rate from tax_rates where country = ?",
    );
    query.in_scope(|| thread::sleep(Duration::from_millis(5)));

    match country {
        "BE" | "NL" => Ok(0.21),
        _ => Err(InvoiceError::TaxRateMissing {
            country: country.to_owned(),
        }),
    }
}

#[tracing::instrument(fields(customer = customer.name))]
fn send_email(customer: &Customer) {
    thread::sleep(Duration::from_millis(10));
    tracing::info!(customer.name, "invoice email sent");
}

/// Reads the invoice template. The file does not exist, so the function always
/// returns an `anyhow` error with context.
#[inline(never)]
fn load_template() -> anyhow::Result<String> {
    std::fs::read_to_string("/does/not/exist/invoice.html").context("loading the invoice template")
}

/// Panics on another thread, so that the job keeps running after the panic hook
/// reports the panic.
fn panic_on_worker_thread() {
    let worker = thread::Builder::new()
        .name("invoice-archiver".to_owned())
        .spawn(archive_invoices);

    if let Ok(worker) = worker {
        let _ = worker.join();
    }
}

#[expect(clippy::panic, reason = "this function exists to test panic reporting")]
#[inline(never)]
fn archive_invoices() {
    let archived: Vec<u32> = Vec::new();
    let first = archived
        .first()
        .copied()
        .unwrap_or_else(|| panic!("no invoices to archive"));
    tracing::info!(first, "archived invoices");
}

/// An error of this job, to show how the Flare client names exception classes.
#[derive(Debug)]
enum InvoiceError {
    TaxRateMissing { country: String },
}

impl fmt::Display for InvoiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TaxRateMissing { country } => write!(f, "no tax rate for country {country}"),
        }
    }
}

impl Error for InvoiceError {}

fn display_id(id: Option<ReportId>) -> String {
    id.map_or_else(
        || "none (Flare is disabled)".to_owned(),
        |id| id.to_string(),
    )
}
