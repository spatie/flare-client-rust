//! The API routes, under `/api`. The routes of the users, the shop, the queue and
//! the fake payment provider all live here.

use laravel::prelude::*;
use serde_json::json;

use crate::http::handlers::{payments, queue, shop, users};

/// Registers the API routes.
pub fn routes(route: &mut Router) {
    route.get("/version", async || Json(json!({ "laravel": laravel::VERSION })));

    route.get("/users", users::index);
    route.get("/users/{user}", users::show);
    route.get("/users/{user}/orders", users::orders);
    route.get("/query-error", users::query_error);

    route.get("/shop/dashboard", shop::dashboard);
    route.get("/shop/products", shop::products);
    route.get("/shop/search/{term}", shop::search);
    route.get("/shop/orders/{order}", shop::order);
    route.get("/shop/customers/{customer}/history", shop::history);
    route.get("/shop/reports/sales", shop::sales_report);
    route.post("/shop/checkout", shop::checkout);

    route.post("/payments/charges", payments::charge);

    route.get("/queue/job", queue::job);
    route.get("/queue/failing", queue::failing);
    route.get("/queue/delayed", queue::delayed);
    route.get("/queue/chain", queue::chain);
    route.get("/queue/batch", queue::batch);
}
