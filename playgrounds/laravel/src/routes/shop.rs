//! The shop routes, under `/api/shop`. The routes do what the endpoints of a real
//! shop do, so their traces are big: tens of queries, concurrent queries, cache
//! reads, an outgoing HTTP request, queued jobs and background work.

use laravel::cache;
use laravel::db;
use laravel::http::{Json, client};
use laravel::routing::{Params, Router};
use laravel::task;
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::jobs::{RefreshTopProducts, SendOrderConfirmation};
use crate::shop;

/// The cache key of the product list.
const PRODUCTS_KEY: &str = "shop:products";

/// Registers the shop routes.
pub fn routes(route: &mut Router) {
    route.get("/shop/dashboard", dashboard);
    route.get("/shop/products", products);
    route.get("/shop/search/{term}", search);
    route.get("/shop/orders/{order}", order);
    route.get("/shop/customers/{customer}/history", history);
    route.get("/shop/reports/sales", sales_report);
    route.post("/shop/checkout", checkout);
}

/// A product of the shop, with the price in cents.
#[derive(Debug, Serialize, Deserialize)]
struct Product {
    id: i64,
    name: String,
    price: i64,
    stock: i64,
}

/// The body of a checkout: the customer and the products in the cart.
#[laravel::input]
#[derive(Debug)]
struct Checkout {
    customer: i64,
    items: Vec<CartItem>,
}

/// A product in the cart.
#[laravel::input]
#[derive(Debug)]
struct CartItem {
    product: i64,
    quantity: i64,
}

/// Shows the numbers of the shop. Four queries run at the same time, the best
/// selling products come from the cache, and the latest orders read their
/// customers one by one, an N+1 query pattern.
async fn dashboard() -> laravel::Result<Json<Value>> {
    let (revenue, orders, customers, low_stock) = task::try_join!(
        db::query!("SELECT COALESCE(SUM(total), 0) FROM orders").scalar::<i64>(),
        db::query!("SELECT COUNT(*) FROM orders").scalar::<i64>(),
        db::query!("SELECT COUNT(*) FROM users").scalar::<i64>(),
        db::query!("SELECT COUNT(*) FROM products WHERE stock < 10").scalar::<i64>(),
    )?;
    let top_products = shop::cached_top_products().await?;

    let latest = db::query!("SELECT id, user_id, total FROM orders ORDER BY id DESC LIMIT 10")
        .select()
        .await?;
    let mut latest_orders = Vec::new();
    for order in &latest {
        let user_id: i64 = order.try_get("user_id")?;
        latest_orders.push(json!({
            "id": order.try_get::<i64>("id")?,
            "customer": shop::customer_name(user_id).await?,
            "total": order.try_get::<i64>("total")?,
        }));
    }

    Ok(Json(json!({
        "revenue": revenue,
        "orders": orders,
        "customers": customers,
        "low_stock": low_stock,
        "top_products": top_products,
        "latest_orders": latest_orders,
    })))
}

/// Lists the products. The cache keeps the list for 30 seconds, so only a cache
/// miss reads the database.
async fn products() -> laravel::Result<Json<Vec<Product>>> {
    let products = cache::remember(PRODUCTS_KEY, 30.seconds(), || async {
        let rows = db::query!("SELECT id, name, price, stock FROM products ORDER BY name")
            .select()
            .await?;

        rows.iter()
            .map(|row| {
                Ok(Product {
                    id: row.try_get("id")?,
                    name: row.try_get("name")?,
                    price: row.try_get("price")?,
                    stock: row.try_get("stock")?,
                })
            })
            .collect::<laravel::Result<Vec<_>>>()
    })
    .await?;

    Ok(Json(products))
}

/// Finds the products whose name contains `term`.
async fn search(Params(term): Params<String>) -> laravel::Result<Json<Value>> {
    let pattern = format!("%{term}%");
    let rows = db::query!("SELECT id, name FROM products WHERE name LIKE {pattern} ORDER BY name")
        .select()
        .await?;
    let names = rows
        .iter()
        .map(|row| row.try_get::<String>("name"))
        .collect::<laravel::Result<Vec<_>>>()?;
    tracing::info!(term = %term, results = names.len(), "searched the products");

    Ok(Json(json!({ "term": term, "products": names })))
}

/// Shows an order. The route reads the order, the customer and the items, and
/// then each product on its own, an N+1 query pattern.
async fn order(Params(id): Params<i64>) -> laravel::Result<Json<Value>> {
    let orders = db::query!("SELECT user_id, total FROM orders WHERE id = {id}")
        .select()
        .await?;
    let Some(order) = orders.first() else {
        return Err(laravel::abort(404));
    };
    let user_id: i64 = order.try_get("user_id")?;
    let customer = shop::customer_name(user_id).await?;

    let items =
        db::query!("SELECT product_id, quantity, price FROM order_items WHERE order_id = {id}")
            .select()
            .await?;
    let mut lines = Vec::new();
    for item in &items {
        let product_id: i64 = item.try_get("product_id")?;
        let name = db::query!("SELECT name FROM products WHERE id = {product_id}")
            .scalar::<String>()
            .await?;
        lines.push(json!({
            "product": name,
            "quantity": item.try_get::<i64>("quantity")?,
            "price": item.try_get::<i64>("price")?,
        }));
    }

    Ok(Json(json!({
        "id": id,
        "customer": customer,
        "total": order.try_get::<i64>("total")?,
        "items": lines,
    })))
}

/// Shows the orders of a customer, with one query for the orders and one query
/// for the products of each order. A customer has about five orders.
async fn history(Params(customer): Params<i64>) -> laravel::Result<Json<Value>> {
    let Some(name) = shop::customer_name(customer).await? else {
        return Err(laravel::abort(404));
    };
    laravel::context::add("customer", customer);

    let orders = db::query!("SELECT id, total FROM orders WHERE user_id = {customer} ORDER BY id")
        .select()
        .await?;
    let mut history = Vec::new();
    let mut spent = 0;
    for order in &orders {
        let order_id: i64 = order.try_get("id")?;
        let total: i64 = order.try_get("total")?;
        spent += total;
        let items = db::query!(
            "SELECT products.name FROM order_items
             JOIN products ON products.id = order_items.product_id
             WHERE order_items.order_id = {order_id}"
        )
        .select()
        .await?;
        let products = items
            .iter()
            .map(|item| item.try_get::<String>("name"))
            .collect::<laravel::Result<Vec<_>>>()?;
        history.push(json!({ "id": order_id, "total": total, "products": products }));
    }

    // The loyalty tier comes from a slow service, so the cache keeps the tier for
    // five minutes.
    let tier: String = cache::remember(
        &format!("shop:tier:{customer}"),
        5.minutes(),
        || async move {
            task::sleep(25.milliseconds()).await;

            Ok(if spent > 50_000 { "gold" } else { "silver" }.to_owned())
        },
    )
    .await?;

    Ok(Json(json!({
        "customer": name,
        "tier": tier,
        "spent": spent,
        "orders": history,
    })))
}

/// Builds the sales report: one query for each product, about 30 queries, and
/// then a slow render step. Flare lists the route as a slow route.
async fn sales_report() -> laravel::Result<Json<Value>> {
    let products = db::query!("SELECT id, name FROM products ORDER BY id")
        .select()
        .await?;
    let mut lines = Vec::new();
    for product in &products {
        let id: i64 = product.try_get("id")?;
        let sales = db::query!(
            "SELECT COALESCE(SUM(quantity), 0) AS sold, COALESCE(SUM(quantity * price), 0) AS revenue
             FROM order_items WHERE product_id = {id}"
        )
        .select()
        .await?;
        let Some(sales) = sales.first() else {
            continue;
        };
        lines.push(json!({
            "product": product.try_get::<String>("name")?,
            "sold": sales.try_get::<i64>("sold")?,
            "revenue": sales.try_get::<i64>("revenue")?,
        }));
    }

    // Rendering the report as a PDF takes a while.
    task::sleep(150.milliseconds()).await;
    tracing::warn!(
        products = lines.len(),
        "the sales report is slow, move the report to a queued job"
    );

    Ok(Json(json!({ "products": lines })))
}

/// Places an order, like the checkout of a real shop:
///
/// 1. The route reads the customer and each product, and checks the stock.
/// 2. The route charges the card at the payment provider, with an outgoing HTTP
///    request.
/// 3. The route stores the order, the items and the new stock in one
///    transaction.
/// 4. The route dispatches the confirmation mail and a refresh of the top
///    products as queued jobs.
/// 5. A background task clears the cached product list.
///
/// An empty cart, an unknown product or too little stock gives a `422`. A
/// declined card gives a `402`. When the payment provider is down, the checkout
/// fails with a server error, which Flare reports.
async fn checkout(Json(checkout): Json<Checkout>) -> laravel::Result<Json<Value>> {
    if checkout.items.is_empty() {
        return Err(laravel::abort_with(422, "the cart is empty"));
    }
    let customer = checkout.customer;
    if shop::customer_name(customer).await?.is_none() {
        return Err(laravel::abort_with(
            422,
            format!("customer {customer} does not exist"),
        ));
    }
    laravel::context::add("customer", customer);

    let mut lines = Vec::new();
    let mut total = 0;
    for item in &checkout.items {
        let product = item.product;
        let rows = db::query!("SELECT price, stock FROM products WHERE id = {product}")
            .select()
            .await?;
        let Some(row) = rows.first() else {
            return Err(laravel::abort_with(
                422,
                format!("product {product} does not exist"),
            ));
        };
        let stock: i64 = row.try_get("stock")?;
        if stock < item.quantity {
            tracing::warn!(product, stock, wanted = item.quantity, "not enough stock");
            return Err(laravel::abort_with(
                422,
                format!("product {product} has {stock} items left"),
            ));
        }
        let price: i64 = row.try_get("price")?;
        total += price * item.quantity;
        lines.push((product, item.quantity, price));
    }

    let charge: Value = client::post(laravel::url::to("/api/payments/charges"))
        .json(json!({ "amount": total, "customer": customer }))
        .ensure_successful()
        .await?
        .json()?;
    if charge.get("status").and_then(Value::as_str) == Some("declined") {
        tracing::warn!(customer, total, "the card was declined");
        return Err(laravel::abort_with(402, "the card was declined"));
    }

    let order_id = db::transaction(async |tx| {
        let order_id = db::query!(tx, "INSERT INTO orders (user_id, total) VALUES ({customer}, {total}) RETURNING id")
            .insert_returning_id()
            .await?
            .unwrap_or_default();
        for &(product, quantity, price) in &lines {
            db::query!(
                tx,
                "INSERT INTO order_items (order_id, product_id, quantity, price) VALUES ({order_id}, {product}, {quantity}, {price})"
            )
            .insert()
            .await?;
            db::query!(tx, "UPDATE products SET stock = stock - {quantity} WHERE id = {product}")
                .update()
                .await?;
        }

        Ok(order_id)
    })
    .await?;

    SendOrderConfirmation { order_id }.dispatch().await?;
    RefreshTopProducts.dispatch().await?;
    task::background(async {
        cache::forget(PRODUCTS_KEY).await?;
        tracing::info!("cleared the cached product list");

        Ok(())
    })?;
    tracing::info!(
        order_id,
        customer,
        total,
        items = lines.len(),
        "placed an order"
    );

    Ok(Json(json!({
        "order": order_id,
        "total": total,
        "charge": charge.get("id"),
    })))
}
