use laravel::cache;
use laravel::queue::job;
use laravel::time::ToSpan;

use crate::shop;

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
