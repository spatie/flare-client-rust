use laravel::console::{Console, command};

use crate::models::{OrderItem, Product};

/// Builds the daily sales report, with one query for the items of each product. The schedule
/// runs this command every minute, so `schedule:work` sends a command trace each minute.
#[command("shop:daily-report")]
async fn daily_report(console: &mut Console) -> laravel::Result<()> {
    let products = Product::query().order_by(Product::id).get().await?;
    let mut revenue = 0;
    for product in &products {
        let items = product.order_items().get().await?;
        revenue += items.iter().map(OrderItem::subtotal).sum::<i64>();
    }
    tracing::info!(products = products.len(), revenue, "built the daily sales report");
    console.info(format!("The shop sold {revenue} cents of {} products", products.len()));

    Ok(())
}
