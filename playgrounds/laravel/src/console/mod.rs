//! The commands of the app. Laravel finds the command functions in the `app`
//! crate, so the app does not register them.

use laravel::console::{Console, command};
use laravel::db;
use laravel::queue;

use crate::jobs::SendNewsletter;
use crate::seeders::CUSTOMERS;

/// Imports the orders.
#[command("import")]
async fn import(console: &mut Console) -> laravel::Result<()> {
    tracing::info!(rows = 3, "imported the orders");
    console.info("Imported the orders");

    Ok(())
}

/// Builds the daily sales report, with one query for each product. The schedule
/// runs this command every minute, so `schedule:work` sends a command trace each
/// minute.
#[command("shop:daily-report")]
async fn daily_report(console: &mut Console) -> laravel::Result<()> {
    let products = db::query!("SELECT id FROM products ORDER BY id")
        .select()
        .await?;
    let mut revenue = 0;
    for product in &products {
        let id: i64 = product.try_get("id")?;
        revenue += db::query!(
            "SELECT COALESCE(SUM(quantity * price), 0) FROM order_items WHERE product_id = {id}"
        )
        .scalar::<i64>()
        .await?
        .unwrap_or_default();
    }
    tracing::info!(
        products = products.len(),
        revenue,
        "built the daily sales report"
    );
    console.info(format!(
        "The shop sold {revenue} cents of {} products",
        products.len()
    ));

    Ok(())
}

/// Dispatches the newsletter job for each customer at once, so the trace of the
/// command has a job span for each customer.
#[command("shop:send-newsletter")]
async fn send_newsletter(console: &mut Console) -> laravel::Result<()> {
    let jobs: Vec<SendNewsletter> = (1..=CUSTOMERS)
        .map(|customer| SendNewsletter { customer })
        .collect();
    let ids = queue::bulk(jobs).await?;
    console.info(format!(
        "Dispatched the newsletter for {} customers",
        ids.len()
    ));

    Ok(())
}
