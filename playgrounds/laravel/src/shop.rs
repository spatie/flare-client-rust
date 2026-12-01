//! The queries of the shop that the routes, the jobs and the commands share.

use laravel::cache;
use laravel::db;
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};

/// The cache key of the best selling products.
pub const TOP_PRODUCTS_KEY: &str = "shop:top-products";

/// A product, with the number of times the shop sold the product.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopProduct {
    /// The id of the product.
    pub id: i64,
    /// The name of the product.
    pub name: String,
    /// The number of sold items of the product.
    pub sold: i64,
}

/// Returns the five best selling products, from the cache when the cache has
/// them. The cache keeps them for a minute.
///
/// # Errors
///
/// Fails when the cache or the database fails.
pub async fn cached_top_products() -> laravel::Result<Vec<TopProduct>> {
    cache::remember(TOP_PRODUCTS_KEY, 1.minutes(), top_products).await
}

/// Reads the five best selling products from the database.
///
/// # Errors
///
/// Fails when the query fails.
pub async fn top_products() -> laravel::Result<Vec<TopProduct>> {
    let rows = db::query!(
        "SELECT products.id, products.name, SUM(order_items.quantity) AS sold
         FROM order_items JOIN products ON products.id = order_items.product_id
         GROUP BY products.id, products.name ORDER BY sold DESC LIMIT 5"
    )
    .select()
    .await?;

    rows.iter()
        .map(|row| {
            Ok(TopProduct {
                id: row.try_get("id")?,
                name: row.try_get("name")?,
                sold: row.try_get("sold")?,
            })
        })
        .collect()
}

/// Returns the name of the customer `id`, or `None` when the customer does not
/// exist.
///
/// # Errors
///
/// Fails when the query fails.
pub async fn customer_name(id: i64) -> laravel::Result<Option<String>> {
    let rows = db::query!("SELECT name FROM users WHERE id = {id}")
        .select()
        .await?;

    rows.first().map(|row| row.try_get("name")).transpose()
}
