//! A fake payment provider, under `/api/payments`. The checkout calls the provider
//! with an outgoing HTTP request, as a real shop calls Stripe. That request sends
//! a `traceparent` header, so the request to the provider is part of the trace of
//! the checkout.

use laravel::http::{Json, StatusCode};
use laravel::routing::Router;
use laravel::task;
use laravel::time::ToSpan;
use serde::Deserialize;
use serde_json::{Value, json};

/// Registers the routes of the payment provider.
pub fn routes(route: &mut Router) {
    route.post("/payments/charges", charge);
}

/// A charge of a card, with the amount in cents.
#[derive(Debug, Deserialize)]
struct Charge {
    amount: i64,
    customer: i64,
}

/// Charges a card. The provider takes 30 to 90 milliseconds. The provider
/// declines one in eleven charges, and is down for one in seventeen charges.
async fn charge(Json(charge): Json<Charge>) -> (StatusCode, Json<Value>) {
    task::sleep((30 + charge.amount % 61).milliseconds()).await;

    if charge.amount % 17 == 0 {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "the payment provider is down" })),
        );
    }
    let status = if charge.amount % 11 == 0 {
        "declined"
    } else {
        "succeeded"
    };

    (
        StatusCode::OK,
        Json(json!({
            "id": format!("ch_{}_{}", charge.customer, charge.amount),
            "status": status,
        })),
    )
}
