//! The checkout of the shop, under `/api/shop/checkout`.

use laravel::cache;
use laravel::db;
use laravel::http::client;
use laravel::model::{create, update};
use laravel::prelude::*;
use laravel::task;
use laravel::validation::InvalidInput;
use serde_json::{Value, json};

use crate::jobs::{RefreshTopProducts, SendOrderConfirmation};
use crate::models::{Order, Product, User};

/// The body of a checkout: the customer and the products in the cart.
#[laravel::input]
#[validate(anyone)]
pub struct Checkout {
    #[validate(required, exists(User::id))]
    pub customer: i64,
    #[validate(bail, required, laravel::validation::Rule::max_items(10))]
    pub items: Vec<CartItem>,
}

/// A product in the cart.
#[laravel::input]
pub struct CartItem {
    #[validate(required, exists(Product::id))]
    pub product: i64,
    #[validate(required, laravel::validation::Rule::min_value(1))]
    pub quantity: i64,
}

/// Places an order, like the checkout of a real shop:
///
/// 1. Validation reads the customer and each product, and the checkout checks the stock.
/// 2. The checkout charges the card at the payment provider, with an outgoing HTTP request.
/// 3. The checkout stores the order, the items and the new stock in one transaction.
/// 4. The checkout dispatches the confirmation mail and a refresh of the top products as queued
///    jobs.
/// 5. A background task clears the cached product list.
///
/// An empty cart, an unknown product or too little stock gives a `422`. A declined card gives a
/// `402`. When the payment provider is down, the checkout fails with a server error, which Flare
/// reports.
pub async fn store(Valid(checkout): Valid<Checkout>) -> laravel::Result<Json<Value>> {
    let customer = User::find_or_fail(checkout.customer).await?;
    laravel::context::add("customer", customer.id);

    let mut lines = products_in_stock(&checkout.items).await?;
    let total = lines.iter().map(|(product, quantity)| product.price * quantity).sum();
    let charge = charge_card(&customer, total).await?;

    let order = db::transaction(async |_| {
        let order = create!(Order { user: &customer, total }).await?;
        for (product, quantity) in &mut lines {
            create!(order.items() {
                product: &*product,
                quantity: *quantity,
                price: product.price,
            })
            .await?;
            update!(product { stock -= *quantity }).await?;
        }

        Ok(order)
    })
    .await?;

    SendOrderConfirmation { order: order.clone() }.dispatch().await?;
    RefreshTopProducts.dispatch().await?;
    task::background(async {
        cache::forget(Product::LIST_CACHE_KEY).await?;
        tracing::info!("cleared the cached product list");

        Ok(())
    })?;
    tracing::info!(
        order = order.id,
        customer = customer.id,
        total,
        items = lines.len(),
        "placed an order"
    );

    Ok(Json(
        json!({ "order": order.id, "total": order.total, "charge": charge }),
    ))
}

/// Returns the product of each item in the cart, with the number of items. Fails with a
/// validation error for each item that has more items than the stock of the product.
async fn products_in_stock(items: &[CartItem]) -> laravel::Result<Vec<(Product, i64)>> {
    let products = Product::find_many(items.iter().map(|item| item.product)).await?;
    let mut errors = InvalidInput::new();
    let mut lines = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let product = products
            .iter()
            .find(|product| product.id == item.product)
            .or_abort(422)?;
        if product.stock < item.quantity {
            tracing::warn!(
                product = product.id,
                stock = product.stock,
                wanted = item.quantity,
                "not enough stock"
            );
            errors.add(
                format!("items.{index}.quantity"),
                format!("Only {} are left in stock.", product.stock),
            );
        }
        lines.push((product.clone(), item.quantity));
    }

    if !errors.is_empty() {
        return Err(errors.into());
    }

    Ok(lines)
}

/// Charges the card of `customer` at the payment provider, and returns the id of the charge.
/// Fails with a `402` when the provider declines the card.
async fn charge_card(customer: &User, amount: i64) -> laravel::Result<Value> {
    let charge: Value = client::post(laravel::url::to("/api/payments/charges"))
        .json(json!({ "amount": amount, "customer": customer.id }))
        .ensure_successful()
        .await?
        .json()?;
    if charge.get("status").and_then(Value::as_str) == Some("declined") {
        tracing::warn!(customer = customer.id, amount, "the card was declined");
        return Err(laravel::abort_with(402, "the card was declined"));
    }

    Ok(charge.get("id").cloned().unwrap_or_default())
}
