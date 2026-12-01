use std::process::ExitCode;

// mimalloc handles a server's many small, short-lived allocations across threads faster than the system allocator...
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The folder of the playground, which is the base path of the app.
const APP_DIR: &str = env!("CARGO_MANIFEST_DIR");

fn main() -> ExitCode {
    // Cargo runs the playground from the root of the workspace, but Laravel reads `.env` and the
    // other files of the app from the current folder. A real app starts in its own folder...
    let _ = dotenvy::from_path(format!("{APP_DIR}/.env"));

    app::configure().with_env("APP_BASE_PATH", APP_DIR).run()
}
