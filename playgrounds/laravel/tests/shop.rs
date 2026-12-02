use laravel::http::client;
use laravel::model::create;
use laravel::queue;
use laravel::testing::prelude::*;

use app::http::handlers::{customer_histories, orders};
use app::jobs::{RefreshTopProducts, SendOrderConfirmation};
use app::models::{Order, OrderItem, Product, User};
use app::seeders;

#[laravel::test]
async fn the_dashboard_counts_the_seeded_shop(app: Application) {
    app.seed(seeders::database).await;

    app.get("/api/shop/dashboard")
        .await
        .assert_ok()
        .assert_json_path("orders", 120)
        .assert_json_path("customers", 24)
        .assert_json_count_at("top_products", 5)
        .assert_json_count_at("latest_orders", 10);
}

#[laravel::test]
async fn the_product_list_comes_from_the_cache(app: Application) -> laravel::Result<()> {
    Product::factory().count(2).create().await?;

    app.get("/api/shop/products").await.assert_ok().assert_json_count(2);
    Product::factory().create().await?;

    app.get("/api/shop/products").await.assert_ok().assert_json_count(2);

    Ok(())
}

#[laravel::test]
async fn the_search_finds_the_products_with_the_term(app: Application) -> laravel::Result<()> {
    create!([
        Product::factory() { name: "Oak desk" },
        Product::factory() { name: "Steel lamp" },
    ])
    .await?;

    app.get("/api/shop/search/desk")
        .await
        .assert_ok()
        .assert_exact_json(json!({ "term": "desk", "products": ["Oak desk"] }));

    Ok(())
}

#[laravel::test]
async fn an_order_is_shown_with_the_customer_and_the_products(app: Application) -> laravel::Result<()> {
    let order = Order::factory()
        .has(Order::items, OrderItem::factory().count(2))
        .create()
        .await?;

    app.get(route!(orders::show, &order)?)
        .await
        .assert_ok()
        .assert_json_path("id", order.id)
        .assert_json_path("user.id", order.user_id)
        .assert_json_count_at("items", 2)
        .assert_json_structure(json!({ "items": { "*": [{ "product": ["name"] }] } }));

    Ok(())
}

#[laravel::test]
async fn an_unknown_order_is_not_found(app: Application) {
    app.get("/api/shop/orders/999999").await.assert_status(404);
}

#[laravel::test]
async fn the_history_of_a_customer_lists_the_orders(app: Application) -> laravel::Result<()> {
    let customer = create!(User::factory() { name: "Ada Lovelace" }).await?;
    Order::factory()
        .for_(Order::user, &customer)
        .has(Order::items, OrderItem::factory())
        .count(2)
        .create()
        .await?;

    app.get(route!(customer_histories::show, &customer)?)
        .await
        .assert_ok()
        .assert_json_path("customer", "Ada Lovelace")
        .assert_json_path("tier", "silver")
        .assert_json_count_at("orders", 2);

    Ok(())
}

#[laravel::test]
async fn the_sales_report_has_a_line_for_each_product(app: Application) -> laravel::Result<()> {
    let product = create!(Product::factory() { name: "Oak desk" }).await?;
    create!(OrderItem::factory() {
        product: &product,
        quantity: 2,
        price: 1_500,
    })
    .await?;

    app.get("/api/shop/reports/sales")
        .await
        .assert_ok()
        .assert_json(json!({ "products": [{ "product": "Oak desk", "sold": 2, "revenue": 3_000 }] }));

    Ok(())
}

#[laravel::test]
async fn the_checkout_places_an_order(app: Application) -> laravel::Result<()> {
    let customer = User::factory().create().await?;
    let product = create!(Product::factory() { price: 1_000, stock: 5 }).await?;
    let payments = client::fake().with(
        "/api/payments/charges",
        json!({ "id": "ch_test", "status": "succeeded" }),
    );
    let queue = queue::fake();

    app.post("/api/shop/checkout")
        .json(json!({
            "customer": customer.id,
            "items": [{ "product": product.id, "quantity": 2 }],
        }))
        .await
        .assert_ok()
        .assert_json_path("total", 2_000)
        .assert_json_path("charge", "ch_test");

    app.assert_database_has("orders", json!({ "user_id": customer.id, "total": 2_000 }))
        .await;
    app.assert_database_has(
        "order_items",
        json!({ "product_id": product.id, "quantity": 2, "price": 1_000 }),
    )
    .await;
    app.assert_database_has("products", json!({ "id": product.id, "stock": 3 }))
        .await;
    payments.assert_sent_count(1);
    queue.assert_pushed::<SendOrderConfirmation>();
    queue.assert_pushed::<RefreshTopProducts>();

    Ok(())
}

#[laravel::test]
async fn the_checkout_rejects_an_empty_cart_and_too_little_stock(app: Application) -> laravel::Result<()> {
    let customer = User::factory().create().await?;
    let product = create!(Product::factory() { stock: 1 }).await?;
    let payments = client::fake();

    app.post("/api/shop/checkout")
        .json(json!({ "customer": customer.id, "items": [] }))
        .await
        .assert_status(422)
        .assert_invalid(&["items"]);
    app.post("/api/shop/checkout")
        .json(json!({
            "customer": customer.id,
            "items": [{ "product": product.id, "quantity": 2 }],
        }))
        .await
        .assert_status(422)
        .assert_invalid(&["items.0.quantity"]);

    payments.assert_sent_count(0);
    app.assert_database_empty("orders").await;

    Ok(())
}

#[laravel::test]
async fn the_checkout_stops_when_the_card_is_declined(app: Application) -> laravel::Result<()> {
    let customer = User::factory().create().await?;
    let product = Product::factory().create().await?;
    let _payments = client::fake().with(
        "/api/payments/charges",
        json!({ "id": "ch_test", "status": "declined" }),
    );

    app.post("/api/shop/checkout")
        .json(json!({
            "customer": customer.id,
            "items": [{ "product": product.id, "quantity": 1 }],
        }))
        .await
        .assert_status(402);

    app.assert_database_empty("orders").await;

    Ok(())
}

#[laravel::test]
async fn the_payment_provider_declines_some_charges_and_is_down_for_others(app: Application) {
    app.post("/api/payments/charges")
        .json(json!({ "amount": 1_000, "customer": 1 }))
        .await
        .assert_ok()
        .assert_json_path("status", "succeeded");
    app.post("/api/payments/charges")
        .json(json!({ "amount": 1_100, "customer": 1 }))
        .await
        .assert_ok()
        .assert_json_path("status", "declined");
    app.post("/api/payments/charges")
        .json(json!({ "amount": 1_700, "customer": 1 }))
        .await
        .assert_status(503);
}
