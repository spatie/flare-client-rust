use laravel::cache;
use laravel::queue;
use laravel::testing::prelude::*;

use app::jobs::{RefreshTopProducts, ResizeImage, SendNewsletter, SendOrderConfirmation, SyncInventory};
use app::models::{Order, OrderItem, Product, TopProduct, User};

#[laravel::test]
async fn resizing_an_image_succeeds(app: Application) {
    app.job(ResizeImage { image: 1 }).await.assert_succeeded();
}

#[laravel::test]
async fn syncing_the_inventory_fails(app: Application) {
    app.job(SyncInventory).await.assert_failed();
}

#[laravel::test]
async fn the_order_confirmation_fails_for_every_seventh_order(app: Application) -> laravel::Result<()> {
    let orders = Order::factory()
        .has(Order::items, OrderItem::factory())
        .count(7)
        .create()
        .await?;

    for order in orders {
        let refused = order.id % 7 == 0;
        let result = app.job(SendOrderConfirmation { order }).await;
        if refused {
            result.assert_failed();
        } else {
            result.assert_succeeded();
        }
    }

    Ok(())
}

#[laravel::test]
async fn refreshing_the_top_products_fills_the_cache(app: Application) -> laravel::Result<()> {
    OrderItem::factory().count(3).create().await?;

    app.job(RefreshTopProducts).await.assert_succeeded();

    let products: Option<Vec<TopProduct>> = cache::get(Product::TOP_SELLING_CACHE_KEY).await?;
    assert_eq!(products.map(|products| products.len()), Some(3));

    Ok(())
}

#[laravel::test]
async fn the_newsletter_command_dispatches_a_job_for_each_customer(app: Application) -> laravel::Result<()> {
    User::factory().count(3).create().await?;
    let queue = queue::fake();

    app.command("shop:send-newsletter").await.assert_successful();

    queue.assert_pushed_times::<SendNewsletter>(3);

    Ok(())
}

#[laravel::test]
async fn the_daily_report_adds_the_revenue_of_each_product(app: Application) -> laravel::Result<()> {
    OrderItem::factory()
        .state(|item, _| item.quantity(2).price(1_500))
        .count(2)
        .create()
        .await?;

    app.command("shop:daily-report")
        .await
        .assert_successful()
        .assert_error_output_contains("The shop sold 6000 cents of 2 products");

    Ok(())
}
