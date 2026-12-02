//! Adds the database queries of each request, command, job and other piece of
//! work to the reports of that piece of work.
//!
//! The `boot` hook of the provider registers a query listener with
//! `laravel::db::listen`. Laravel calls the listener after each successful
//! query, inside the span of the query. The span sits inside the work span of
//! the request or the job, so the query goes to the Flare scope of that piece of
//! work. See [`work_scope`](crate::work_scope).
//!
//! A query event has the SQL with every literal replaced by `?`, the name of the
//! connection, the time of the query and the place in the code that built the
//! query. The event never has the bound values.
//!
//! The listener needs the `database` feature of this crate, because
//! `laravel::db` exists only with the `database` feature of Laravel. The driver
//! features, like `database-postgres`, turn on `database`. Without the feature,
//! the provider records no queries.

#[cfg(feature = "database")]
mod literals;

use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(feature = "database")]
use flareapp_otlp::KeyValue;

/// Decides in the `register` hook whether the `boot` hook registers the query
/// listener. The listener is off until the `register` hook turns the listener on.
#[derive(Debug, Default)]
pub(crate) struct QueryListener(AtomicBool);

impl QueryListener {
    /// Makes [`listen`](Self::listen) register the listener. The `register` hook
    /// calls this function when the Flare client runs and the `report_queries`
    /// setting is on.
    pub(crate) fn turn_on(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Registers the query listener with Laravel, when the listener is on. Does
    /// nothing without the `database` feature.
    pub(crate) fn listen(&self) {
        if self.0.load(Ordering::Relaxed) {
            #[cfg(feature = "database")]
            laravel::db::listen(record);
        }
    }
}

/// Adds `query` to the Flare scope of the current piece of work.
///
/// A query outside a piece of work, like the poll of a queue worker, has no work
/// scope. In the app-wide scope, every report shows the query. So the listener
/// drops such a query. The listener also drops a query whose SQL does not parse,
/// because that SQL can still have a value.
#[cfg(feature = "database")]
fn record(query: &laravel::db::QueryInfo) {
    if !crate::work_scope::inside_work() {
        return;
    }
    let Some(sql) = literals::without_literals(&query.sql, query.driver) else {
        return;
    };
    let attributes = vec![
        KeyValue::new("laravel.db.connection", query.connection.clone()),
        KeyValue::new("code.file.path", query.location.file()),
        KeyValue::new("code.line.number", i64::from(query.location.line())),
    ];
    flareapp_core::add_query(sql, *query.elapsed, attributes);
}
