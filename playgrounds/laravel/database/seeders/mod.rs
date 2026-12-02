use laravel::db::seeder;
use laravel::model::{Faker, create};

use crate::models::{Order, OrderItem, Product, User};

/// Adds 24 customers, 30 products and 120 orders with one to four items each.
///
/// The fake data is the same on each run. The factories insert each row with its own query, so
/// the trace of `migrate --seed` has hundreds of query spans.
#[seeder(default, without_events)]
pub async fn database() -> laravel::Result<()> {
    Faker::seed(42);

    let test_user = create!(User::factory() {
        name: "Test User",
        email: "test@example.com",
    })
    .await?;

    let mut customers = User::factory().count(23).create().await?;
    customers.push(test_user);
    let products = Product::factory().count(30).create().await?;

    for items in 1..=4 {
        Order::factory()
            .totaled()
            .count(30)
            .has(Order::items, OrderItem::factory().count(items))
            .recycle(&customers)
            .recycle(&products)
            .create()
            .await?;
    }

    Ok(())
}
