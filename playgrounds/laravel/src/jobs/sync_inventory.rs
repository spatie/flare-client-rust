use laravel::db;
use laravel::queue::job;
use laravel::time::ToSpan;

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
