//! The orders of the shop, under `/api/shop/orders/{order}`.

use laravel::prelude::*;

use crate::models::{Order, OrderItem};

/// Shows an order with its customer and its items. Each item then reads its product on its own,
/// an N+1 query pattern.
pub async fn show(mut order: Order) -> laravel::Result<Json<Order>> {
    order.load((Order::user, Order::items)).await?;
    // On purpose: `Order::items.with(OrderItem::product)` reads every product with one query...
    for item in order.items.iter_mut() {
        item.load(OrderItem::product).await?;
    }

    Ok(Json(order))
}
