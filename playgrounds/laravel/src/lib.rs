//! A small Laravel for Rust app to try the Flare client by hand, laid out like a
//! real Laravel app.
//!
//! - `src/main.rs` runs the app, and this crate, `app`, configures the app.
//! - `src/routes/web.rs` and `src/routes/api.rs` hold the routes. Each route tries
//!   one feature of the Flare client.
//! - `src/console` holds the commands, which Laravel finds in the `app` crate.
//! - `src/seeders.rs` fills the tables of `database/migrations` with a few rows.
//!
//! Set up the app once, from the root of the workspace:
//!
//! 1. Copy `.env.example` to `.env`, and set `FLARE_KEY`.
//! 2. Run `cargo run -p laravel-playground -- key:generate --show`, and set the key
//!    as `APP_KEY` in `.env`. The web routes need the key for their cookies.
//! 3. Run `cargo run -p laravel-playground -- migrate --seed`.
//!
//! Then start the server with `cargo run -p laravel-playground -- serve`.

pub mod console;
pub mod routes;
pub mod seeders;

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
        .with_migrations(laravel::db::migrations!("database/migrations"))
}
