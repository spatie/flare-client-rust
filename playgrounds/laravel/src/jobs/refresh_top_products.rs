use laravel::cache;
use laravel::prelude::*;
use laravel::queue::{Queueable, job};

use crate::models::Product;

/// Reads the best selling products again, and stores them in the cache.
#[derive(Queueable)]
pub struct RefreshTopProducts;

#[job]
impl RefreshTopProducts {
    async fn handle(self) -> laravel::Result<()> {
        let products = Product::top_selling().await?;
        cache::put(Product::TOP_SELLING_CACHE_KEY, &products, 1.minutes()).await?;
        tracing::info!(products = products.len(), "refreshed the top products");

        Ok(())
    }
}
