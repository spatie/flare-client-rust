//! Checks the API routes and the shop on an in-memory SQLite database with the
//! seed data.

#![allow(
    missing_docs,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::impl_trait_in_params,
    clippy::unused_async_trait_impl,
    unused_qualifications,
    unreachable_pub,
    missing_debug_implementations,
    clippy::return_self_not_must_use,
    reason = "the layout comes from `laravel new`, and the Laravel macros generate public items"
)]

use laravel::http::client;
use laravel::testing::prelude::*;

use app::seeders;

/// Returns the test app with the seed data.
fn seeded() -> Application {
    app::testing::configure().seed(seeders::database).create()
}

#[laravel::test(app = seeded)]
async fn the_api_routes_read_the_seeded_database(app: Application) {
    app.get("/api/users")
        .await
        .assert_ok()
        .assert_see("Grace Lovelace, Alan Lovelace");
    app.get("/api/users/2/orders")
        .await
        .assert_ok()
        .assert_see("Alan Lovelace has 5 orders");
    app.get("/api/users/99").await.assert_status(404);
}

#[laravel::test(app = seeded)]
async fn the_shop_routes_answer(app: Application) {
    app.get("/api/shop/dashboard")
        .await
        .assert_ok()
        .assert_json_path("orders", 120)
        .assert_json_path("customers", 24);
    // The first request fills the cache, and the second request reads the cache.
    app.get("/api/shop/products").await.assert_ok();
    app.get("/api/shop/products").await.assert_ok();
    app.get("/api/shop/search/desk")
        .await
        .assert_ok()
        .assert_json_path("term", "desk");
    app.get("/api/shop/orders/1")
        .await
        .assert_ok()
        .assert_json_path("id", 1);
    app.get("/api/shop/orders/999").await.assert_status(404);
    app.get("/api/shop/customers/2/history")
        .await
        .assert_ok()
        .assert_json_path("customer", "Alan Lovelace");
    app.get("/api/shop/reports/sales").await.assert_ok();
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

#[laravel::test(app = seeded)]
async fn the_checkout_places_an_order(app: Application) {
    app.scope(async || {
        let _payments = client::fake().with(
            "/api/payments/charges",
            json!({ "id": "ch_test", "status": "succeeded" }),
        );

        app.post("/api/shop/checkout")
            .json(json!({ "customer": 1, "items": [] }))
            .await
            .assert_status(422);
        app.post("/api/shop/checkout")
            .json(json!({
                "customer": 1,
                "items": [
                    { "product": 1, "quantity": 1 },
                    { "product": 2, "quantity": 2 },
                ],
            }))
            .await
            .assert_ok()
            .assert_json_path("order", 121)
            .assert_json_path("charge", "ch_test");
        app.get("/api/shop/orders/121")
            .await
            .assert_ok()
            .assert_json_path("customer", "Grace Lovelace");
    })
    .await;
}

#[laravel::test(app = seeded)]
async fn the_queue_routes_dispatch_jobs(app: Application) {
    // The `sync` connection runs each job right away, and ignores the delay.
    app.get("/api/queue/job").await.assert_ok();
    app.get("/api/queue/delayed").await.assert_ok();
    app.get("/api/queue/chain").await.assert_ok();
    app.get("/api/queue/batch").await.assert_ok();
    // On the `sync` connection, the error of the job is the error of the request.
    app.get("/api/queue/failing").await.assert_status(500);
    app.command("shop:send-newsletter").await.assert_successful();
}
