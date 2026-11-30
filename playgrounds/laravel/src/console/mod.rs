//! The commands of the app. Laravel finds the command functions in the `app`
//! crate, so the app does not register them.

use laravel::console::{Console, command};

/// Imports the orders.
#[command("import")]
async fn import(console: &mut Console) -> laravel::Result<()> {
    tracing::info!(rows = 3, "imported the orders");
    console.info("Imported the orders");

    Ok(())
}
