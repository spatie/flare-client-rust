//! The dashboard of the shop, under `/api/shop/dashboard`.

use laravel::cache;
use laravel::prelude::*;
use laravel::task;
use serde_json::{Value, json};

use crate::models::{Order, Product, User};

/// Shows the numbers of the shop. Four queries run at the same time, the best selling products
/// come from the cache, and the latest orders read their customers one by one, an N+1 query
/// pattern.
pub async fn show() -> laravel::Result<Json<Value>> {
    let (revenue, orders, customers, low_stock) = task::try_join!(
        Order::query().sum::<i64>(Order::total),
        Order::query().count(),
        User::query().count(),
        Product::query().filter(Product::is_low_on_stock()).count(),
    )?;
    let top_products = cache::remember(Product::TOP_SELLING_CACHE_KEY, 1.minutes(), Product::top_selling).await?;

    let mut latest_orders = Order::query().order_by(Order::id.desc()).limit(10).get().await?;
    // On purpose: `latest_orders.load(Order::user)` reads every customer with one query...
    for order in &mut latest_orders {
        order.load(Order::user).await?;
    }

    Ok(Json(json!({
        "revenue": revenue.unwrap_or_default(),
        "orders": orders,
        "customers": customers,
        "low_stock": low_stock,
        "top_products": top_products,
        "latest_orders": latest_orders,
    })))
}
