use laravel::prelude::*;
use laravel::queue::{Queueable, job};
use laravel::task;

use crate::models::{Order, OrderItem};

/// Sends the confirmation mail of an order.
///
/// The mail server refuses every seventh order, so the job fails, tries again after two seconds,
/// and fails for good. Flare then gets a report of the job.
#[derive(Queueable)]
pub struct SendOrderConfirmation {
    pub order: Order,
}

#[job(tries = 2, backoff = [2.seconds()])]
impl SendOrderConfirmation {
    async fn handle(self) -> laravel::Result<()> {
        let mut order = self.order;
        order.load((Order::user, Order::items.with(OrderItem::product))).await?;

        // Rendering and sending the mail takes a moment...
        task::sleep(40.milliseconds()).await;
        if order.id % 7 == 0 {
            return Err(laravel::Error::msg("the mail server refused the connection"));
        }
        tracing::info!(
            order = order.id,
            customer = %order.user.name,
            total = order.total,
            items = order.items.len(),
            "sent the order confirmation"
        );

        Ok(())
    }
}
