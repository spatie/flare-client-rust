use laravel::console::{Console, command};

/// Imports the orders.
#[command("import")]
async fn import(console: &mut Console) -> laravel::Result<()> {
    tracing::info!(rows = 3, "imported the orders");
    console.info("Imported the orders");

    Ok(())
}
