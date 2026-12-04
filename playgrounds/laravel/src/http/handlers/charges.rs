//! A fake payment provider, under `/api/payments/charges`. The checkout calls the provider with
//! an outgoing HTTP request, as a real shop calls Stripe. That request sends a `traceparent`
//! header, so the request to the provider is part of the trace of the checkout.

use laravel::prelude::*;
use laravel::task;
use serde_json::{Value, json};

/// A charge of a card, with the amount in cents.
#[laravel::input]
#[validate(anyone)]
pub struct NewCharge {
    /// The amount in cents.
    #[validate(required, laravel::validation::Rule::min_value(1))]
    pub amount: i64,
    #[validate(required)]
    pub customer: i64,
}

/// Charges a card. The provider takes 30 to 90 milliseconds. The provider declines one in eleven
/// charges, and is down for one in seventeen charges.
pub async fn store(Valid(charge): Valid<NewCharge>) -> (StatusCode, Json<Value>) {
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
