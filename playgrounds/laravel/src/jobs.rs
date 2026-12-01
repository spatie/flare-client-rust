//! The queued jobs of the shop. The checkout dispatches the jobs, and
//! `queue:work` runs them. Laravel stores the trace of the checkout in each job, so
//! each attempt of a job is a span in the trace of the checkout.

use laravel::cache;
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
            return Err(laravel::Error::msg(
                "the mail server refused the connection",
            ));
        }
        tracing::info!(order_id, customer = %name, total, items = items.len(), "sent the order confirmation");

        Ok(())
    }
}

/// Reads the best selling products again, and stores them in the cache.
#[derive(Debug, laravel::queue::Queueable)]
pub struct RefreshTopProducts;

#[job]
impl RefreshTopProducts {
    async fn handle(self) -> laravel::Result<()> {
        let products = shop::top_products().await?;
        cache::put(shop::TOP_PRODUCTS_KEY, &products, 1.minutes()).await?;
        tracing::info!(products = products.len(), "refreshed the top products");

        Ok(())
    }
}

/// Makes the thumbnails of an image. The job always succeeds.
#[derive(Debug, laravel::queue::Queueable)]
pub struct ResizeImage {
    /// The id of the image.
    pub image: i64,
}

#[job]
impl ResizeImage {
    async fn handle(self) -> laravel::Result<()> {
        // Resizing takes 30 to 80 milliseconds.
        laravel::task::sleep((30 + self.image * 13 % 51).milliseconds()).await;
        tracing::info!(image = self.image, "resized the image");

        Ok(())
    }
}

/// Sends the stock of the shop to the warehouse. The warehouse never answers, so
/// the job fails three times, a second apart, and then fails for good. Flare then
/// gets a report of the job, and the trace has a span for each attempt.
#[derive(Debug, laravel::queue::Queueable)]
pub struct SyncInventory;

#[job(tries = 3, backoff = [1.seconds()])]
impl SyncInventory {
    async fn handle(self) -> laravel::Result<()> {
        let products = db::query!("SELECT COUNT(*) FROM products")
            .scalar::<i64>()
            .await?
            .unwrap_or_default();
        laravel::task::sleep(100.milliseconds()).await;
        tracing::warn!(products, "the warehouse did not answer");

        Err(laravel::Error::msg("the warehouse API timed out"))
    }
}

/// Sends the newsletter to one customer.
#[derive(Debug, laravel::queue::Queueable)]
pub struct SendNewsletter {
    /// The id of the customer.
    pub customer: i64,
}

#[job]
impl SendNewsletter {
    async fn handle(self) -> laravel::Result<()> {
        let name = shop::customer_name(self.customer).await?;
        laravel::task::sleep(20.milliseconds()).await;
        tracing::info!(customer = self.customer, name = ?name, "sent the newsletter");

        Ok(())
    }
}
