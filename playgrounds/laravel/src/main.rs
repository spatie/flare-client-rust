//! A small Laravel for Rust app to try the Flare client by hand.
//!
//! Start the server with `cargo run -p laravel-playground -- serve`. Each route
//! tries one feature of the Flare client. `cargo run -p laravel-playground --
//! import` runs a command, which Flare lists under Commands.
//!
//! The `/users` routes query a SQLite database. Without `DATABASE_URL`, the
//! database is a file in the temporary folder of the system.

mod users;

use std::process::ExitCode;

use laravel::console::Console;
use laravel::routing::Router;

use flareapp::laravel::Flare;

/// Imports the orders.
#[derive(clap::Parser)]
#[command(name = "import")]
struct Import;

#[laravel::console::command]
impl Import {
    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "Laravel commands are async"
    )]
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        tracing::info!(rows = 3, "imported the orders");
        console.info("Imported the orders");

        Ok(())
    }
}

fn routes(route: &mut Router) {
    route.get("/", async || "The Flare playground for Laravel for Rust");
    // A failed request: an error with a `500` status.
    route.get("/error", async || {
        Err::<String, _>(laravel::Error::msg("the refund gateway timed out"))
    });
    // An error that the app reports itself, and handles.
    route.get("/report", async || {
        laravel::report(std::io::Error::other("the disk is full"));

        "Reported an error, and carried on"
    });
    route.get("/panic", panicking);
    route.get("/log", async || {
        tracing::info!(user = 42, "the user logged in");
        tracing::warn!("the cache is almost full");

        "Logged two lines"
    });
    route.get("/users", users::index);
    route.get("/users/{user}", users::show);
    route.get("/users/{user}/orders", users::orders);
    route.get("/query-error", users::query_error);
}

#[expect(clippy::panic, reason = "the route tries a panic")]
async fn panicking() -> &'static str {
    panic!("the card reader broke")
}

fn main() -> ExitCode {
    // `.env` is optional, because the variables can also come from the shell.
    let _ = dotenvy::from_path(concat!(env!("CARGO_MANIFEST_DIR"), "/.env"));

    let mut app = laravel::Application::configure();
    if std::env::var_os("DATABASE_URL").is_none() {
        let path = std::env::temp_dir().join("flare-laravel-playground.sqlite");
        app = app.with_env("DB_CONNECTION", "sqlite").with_env(
            "DATABASE_URL",
            format!("sqlite://{}?mode=rwc", path.display()),
        );
    }

    app.booted(|_| users::create_tables())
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
            routing.routes(routes);
        })
        .with_commands(|commands, _| {
            commands.add::<Import>();
        })
        .run()
}
