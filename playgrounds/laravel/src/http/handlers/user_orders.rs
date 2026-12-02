//! The orders of a user, under `/api/users/{user}/orders`.

use crate::models::{Order, User};

/// Lists the totals of the orders of a user, with two queries in one request.
pub async fn index(user: User) -> laravel::Result<String> {
    let totals = user.orders().order_by(Order::id).pluck(Order::total).await?;

    Ok(format!("{} has {} orders: {totals:?}", user.name, totals.len()))
}
