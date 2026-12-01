#![allow(
    missing_docs,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::impl_trait_in_params,
    clippy::unused_async_trait_impl,
    unused_qualifications,
    unreachable_pub,
    missing_debug_implementations,
    clippy::return_self_not_must_use,
    reason = "the layout comes from `laravel new`, and the Laravel macros generate public items"
)]

use std::process::ExitCode;

// mimalloc handles a server's many small, short-lived allocations across threads faster than the system allocator...
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The folder of the playground, which is the base path of the app.
const APP_DIR: &str = env!("CARGO_MANIFEST_DIR");

fn main() -> ExitCode {
    // `.env` is optional, because the variables can also come from the shell.
    let _ = dotenvy::from_path(format!("{APP_DIR}/.env"));

    let mut app = app::configure();
    // Cargo runs the playground from the workspace, not from the folder of the app.
    // A real app starts in its own folder, so a real app needs neither setting.
    if std::env::var_os("APP_BASE_PATH").is_none() {
        app = app.with_env("APP_BASE_PATH", APP_DIR);
    }
    if std::env::var_os("DATABASE_URL").is_none() {
        app = app.with_env("DB_CONNECTION", "sqlite").with_env(
            "DATABASE_URL",
            format!("sqlite://{APP_DIR}/storage/app/database.sqlite?mode=rwc"),
        );
    }

    app.run()
}
