use laravel::prelude::*;
use serde_json::json;

use crate::http::handlers::{
    charges, checkouts, customer_histories, dashboard, orders, product_searches, products, queue, sales_reports,
    unpaid_invoices, user_orders, users,
};

pub fn routes(route: &mut Router) {
    route.get("/version", async || Json(json!({ "laravel": laravel::VERSION })));

    route.get("/users", users::index);
    route.get("/users/{user}", users::show);
    route.get("/users/{user}/orders", user_orders::index);
    route.get("/query-error", unpaid_invoices::index);

    route.get("/shop/dashboard", dashboard::show);
    route.get("/shop/products", products::index);
    route.get("/shop/search/{term}", product_searches::show);
    route.get("/shop/orders/{order}", orders::show);
    route.get("/shop/customers/{user}/history", customer_histories::show);
    route.get("/shop/reports/sales", sales_reports::show);
    route.post("/shop/checkout", checkouts::store);

    route.post("/payments/charges", charges::store);

    route.get("/queue/job", queue::job);
    route.get("/queue/failing", queue::failing);
    route.get("/queue/delayed", queue::delayed);
    route.get("/queue/chain", queue::chain);
    route.get("/queue/batch", queue::batch);
}
