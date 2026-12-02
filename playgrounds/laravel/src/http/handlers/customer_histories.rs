//! The order history of a customer, under `/api/shop/customers/{user}/history`.

use laravel::cache;
use laravel::prelude::*;
use laravel::task;
use serde_json::{Value, json};

use crate::models::{Order, OrderItem, User};

/// Shows the orders of a customer, with one query for the orders, and two queries for the items
/// and the products of each order. A customer has about five orders.
pub async fn show(customer: User) -> laravel::Result<Json<Value>> {
    laravel::context::add("customer", customer.id);

    let mut orders = customer.orders().order_by(Order::id).get().await?;
    for order in &mut orders {
        order.load(Order::items.with(OrderItem::product)).await?;
    }
    let spent: i64 = orders.iter().map(|order| order.total).sum();

    // The loyalty tier comes from a slow service, so the cache keeps the tier for five minutes...
    let tier: String = cache::remember(&format!("shop:tier:{}", customer.id), 5.minutes(), || async move {
        task::sleep(25.milliseconds()).await;

        Ok(if spent > 50_000 { "gold" } else { "silver" }.to_owned())
    })
    .await?;

    Ok(Json(json!({
        "customer": customer.name,
        "tier": tier,
        "spent": spent,
        "orders": orders,
    })))
}
