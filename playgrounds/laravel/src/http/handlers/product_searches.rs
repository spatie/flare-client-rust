//! The product search, under `/api/shop/search/{term}`.

use laravel::prelude::*;
use serde_json::{Value, json};

use crate::models::Product;

/// Finds the products whose name contains `term`.
pub async fn show(Params(term): Params<String>) -> laravel::Result<Json<Value>> {
    let names = Product::query()
        .filter(Product::name.contains(&term))
        .order_by(Product::name)
        .pluck(Product::name)
        .await?;
    tracing::info!(term = %term, results = names.len(), "searched the products");

    Ok(Json(json!({ "term": term, "products": names })))
}
