//! The products of the shop, under `/api/shop/products`.

use laravel::cache;
use laravel::prelude::*;

use crate::models::{ListedProduct, Product};

/// Lists the products. The cache keeps the list for 30 seconds, so only a cache miss reads the
/// database.
pub async fn index() -> laravel::Result<Json<Vec<ListedProduct>>> {
    let products = cache::remember(Product::LIST_CACHE_KEY, 30.seconds(), || async {
        let products = Product::query().order_by(Product::name).get().await?;

        Ok(products.into_iter().map(ListedProduct::from).collect::<Vec<_>>())
    })
    .await?;

    Ok(Json(products))
}
