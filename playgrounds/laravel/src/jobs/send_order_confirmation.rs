use laravel::db;
use laravel::queue::job;
use laravel::time::ToSpan;

use crate::shop;

/// Sends the confirmation mail of an order.
///
/// The mail server refuses every seventh order, so the job fails, tries again
/// after two seconds, and fails for good. Flare then gets a report of the job.
#[derive(Debug, laravel::queue::Queueable)]
pub struct SendOrderConfirmation {
    /// The id of the order.
    pub order_id: i64,
}

#[job(tries = 2, backoff = [2.seconds()])]
impl SendOrderConfirmation {
    async fn handle(self) -> laravel::Result<()> {
        let order_id = self.order_id;
        let orders = db::query!("SELECT user_id, total FROM orders WHERE id = {order_id}")
            .select()
            .await?;
        let Some(order) = orders.first() else {
            return Ok(());
        };
        let user_id: i64 = order.try_get("user_id")?;
        let total: i64 = order.try_get("total")?;
        let name = shop::customer_name(user_id).await?.unwrap_or_default();
        let items = db::query!(
            "SELECT products.name, order_items.quantity FROM order_items
             JOIN products ON products.id = order_items.product_id
             WHERE order_items.order_id = {order_id}"
        )
        .select()
        .await?;

        // Rendering and sending the mail takes a moment.
        laravel::task::sleep(40.milliseconds()).await;
        if order_id % 7 == 0 {
            return Err(laravel::Error::msg("the mail server refused the connection"));
        }
        tracing::info!(order_id, customer = %name, total, items = items.len(), "sent the order confirmation");

        Ok(())
    }
}
