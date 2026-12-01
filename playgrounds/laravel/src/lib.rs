//! A small Laravel for Rust app to try the Flare client by hand, laid out like a
//! real Laravel app.
//!
//! - `src/main.rs` runs the app, and this crate, `app`, configures the app.
//! - `src/routes/web.rs` and `src/routes/api.rs` hold the routes. Each route tries
//!   one feature of the Flare client.
//! - `src/routes/shop.rs` holds the routes of a small shop, with big traces: many
//!   queries, the cache, queued jobs, background work and a call to the fake
//!   payment provider in `src/routes/payments.rs`.
//! - `src/routes/queue.rs` dispatches jobs in each way that Laravel offers: one
//!   job, a failing job, a delayed job, a chain and a batch.
//! - `src/jobs.rs` holds the queued jobs, and `src/console` holds the commands.
//!   Laravel finds both in the `app` crate. `shop:send-newsletter` dispatches a
//!   job for each customer.
//! - `src/seeders.rs` fills the tables of `database/migrations` with customers,
//!   products and orders.
//!
//! Set up the app once, from the root of the workspace:
//!
//! 1. Copy `.env.example` to `.env`, and set `FLARE_KEY`.
//! 2. Run `cargo run -p laravel-playground -- key:generate --show`, and set the key
//!    as `APP_KEY` in `.env`. The web routes need the key for their cookies.
//! 3. Run `cargo run -p laravel-playground -- migrate:fresh --seed`.
//!
//! Then start each part in its own terminal:
//!
//! - the server: `cargo run -p laravel-playground -- serve`
//! - the queue worker: `cargo run -p laravel-playground -- queue:work`
//! - the scheduler, optional: `cargo run -p laravel-playground -- schedule:work`
//!
//! `playgrounds/laravel/traffic.sh` sends a mix of requests to the server, like
//! the visitors of a shop do.

pub mod console;
pub mod jobs;
pub mod routes;
pub mod seeders;
pub mod shop;

use laravel::Application;
use laravel::foundation::ApplicationBuilder;

use flareapp::laravel::Flare;

/// Returns the configured app. `src/main.rs` runs the app, and the tests build the
/// app from this function too.
pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_providers(|providers| {
            providers.add(flareapp::laravel::provider(flareapp::config!()));
        })
        .with_config(|config, _| {
            let flare = config.section_mut::<Flare>();
            flare.traces_sample_rate = Some(1.0);
            flare.debug = Some(true);
            flare.send_logs = Some(tracing::Level::INFO);
        })
        .with_routing(|routing, _| {
            routing.web(routes::web::routes).api(routes::api::routes);
        })
        .with_schedule(|schedule, _| {
            schedule.command("shop:daily-report").every_minute();
        })
        .with_migrations(laravel::db::migrations!("database/migrations"))
}
