//! The sales report of the shop, under `/api/shop/reports/sales`.

use laravel::prelude::*;
use laravel::task;
use serde_json::{Value, json};

use crate::models::{OrderItem, Product};

/// Builds the sales report: one query for the items of each product, about 30 queries, and then
/// a slow render step. Flare lists the route as a slow route.
pub async fn show() -> laravel::Result<Json<Value>> {
    let products = Product::query().order_by(Product::id).get().await?;
    let mut lines = Vec::new();
    // On purpose: `with_sum` on the product query sums the items in the same query...
    for product in &products {
        let items = product.order_items().get().await?;
        lines.push(json!({
            "product": product.name,
            "sold": items.iter().map(|item| item.quantity).sum::<i64>(),
            "revenue": items.iter().map(OrderItem::subtotal).sum::<i64>(),
        }));
    }

    // Rendering the report as a PDF takes a while...
    task::sleep(150.milliseconds()).await;
    tracing::warn!(
        products = lines.len(),
        "the sales report is slow, move the report to a queued job"
    );

    Ok(Json(json!({ "products": lines })))
}
