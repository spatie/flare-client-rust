//! The API routes, under `/api`. They query the database, so each query becomes a
//! query span in the trace of its request. The routes of the shop, of the queue
//! and of the fake payment provider are under `/api` too.

use laravel::db;
use laravel::routing::{Params, Router};

/// Registers the API routes.
pub fn routes(route: &mut Router) {
    route.get("/users", index);
    route.get("/users/{user}", show);
    route.get("/users/{user}/orders", orders);
    route.get("/query-error", query_error);
    super::shop::routes(route);
    super::payments::routes(route);
    super::queue::routes(route);
}

/// Lists the users, with one query.
async fn index() -> laravel::Result<String> {
    let users = db::query!("SELECT id, name FROM users ORDER BY id")
        .select()
        .await?;
    let names = users
        .iter()
        .map(|user| user.try_get::<String>("name"))
        .collect::<laravel::Result<Vec<_>>>()?;

    Ok(names.join(", "))
}

/// Shows one user, with a query that binds the id from the route.
async fn show(Params(id): Params<i64>) -> laravel::Result<String> {
    let users = db::query!("SELECT name, email FROM users WHERE id = {id}")
        .select()
        .await?;
    let Some(user) = users.first() else {
        return Err(laravel::abort(404));
    };
    let name: String = user.try_get("name")?;
    let email: String = user.try_get("email")?;

    Ok(format!("{name} <{email}>"))
}

/// Shows the orders of a user, with two queries in one request.
async fn orders(Params(id): Params<i64>) -> laravel::Result<String> {
    let users = db::query!("SELECT name FROM users WHERE id = {id}")
        .select()
        .await?;
    let Some(user) = users.first() else {
        return Err(laravel::abort(404));
    };
    let name: String = user.try_get("name")?;
    let orders = db::query!("SELECT total FROM orders WHERE user_id = {id} ORDER BY id")
        .select()
        .await?;
    let totals = orders
        .iter()
        .map(|order| order.try_get::<i64>("total"))
        .collect::<laravel::Result<Vec<_>>>()?;

    Ok(format!("{name} has {} orders: {totals:?}", totals.len()))
}

/// Queries a table that does not exist, so the query fails, and the request
/// fails too.
async fn query_error() -> laravel::Result<String> {
    db::query!("SELECT * FROM invoices WHERE paid = 0")
        .select()
        .await?;

    Ok("The query worked".to_owned())
}
