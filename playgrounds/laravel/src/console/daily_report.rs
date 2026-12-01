use laravel::console::{Console, command};
use laravel::db;

/// Builds the daily sales report, with one query for each product. The schedule
/// runs this command every minute, so `schedule:work` sends a command trace each
/// minute.
#[command("shop:daily-report")]
async fn daily_report(console: &mut Console) -> laravel::Result<()> {
    let products = db::query!("SELECT id FROM products ORDER BY id").select().await?;
    let mut revenue = 0;
    for product in &products {
        let id: i64 = product.try_get("id")?;
        revenue += db::query!("SELECT COALESCE(SUM(quantity * price), 0) FROM order_items WHERE product_id = {id}")
            .scalar::<i64>()
            .await?
            .unwrap_or_default();
    }
    tracing::info!(products = products.len(), revenue, "built the daily sales report");
    console.info(format!("The shop sold {revenue} cents of {} products", products.len()));

    Ok(())
}
