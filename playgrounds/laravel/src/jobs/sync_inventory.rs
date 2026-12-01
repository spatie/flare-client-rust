use laravel::prelude::*;
use laravel::queue::{Queueable, job};
use laravel::task;

use crate::models::Product;

/// Sends the stock of the shop to the warehouse. The warehouse never answers, so the job fails
/// three times, a second apart, and then fails for good. Flare then gets a report of the job, and
/// the trace has a span for each attempt.
#[derive(Queueable)]
pub struct SyncInventory;

#[job(tries = 3, backoff = [1.seconds()])]
impl SyncInventory {
    async fn handle(self) -> laravel::Result<()> {
        let products = Product::query().count().await?;
        task::sleep(100.milliseconds()).await;
        tracing::warn!(products, "the warehouse did not answer");

        Err(laravel::Error::msg("the warehouse API timed out"))
    }
}
