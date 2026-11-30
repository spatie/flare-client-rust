//! The routes that query the database. Each query becomes a query span in the
//! trace of its request.

use laravel::db;
use laravel::routing::Params;

/// Creates the tables with a few rows, when the tables are new.
pub(crate) async fn create_tables() -> laravel::Result<()> {
    db::query!(
        "CREATE TABLE IF NOT EXISTS users (id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT NOT NULL)"
    )
    .statement()
    .await?;
    db::query!(
        "CREATE TABLE IF NOT EXISTS orders (id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, total INTEGER NOT NULL)"
    )
    .statement()
    .await?;
    db::query!(
        "INSERT OR IGNORE INTO users (id, name, email) VALUES (1, 'Ada Lovelace', 'ada@example.com'), (2, 'Grace Hopper', 'grace@example.com')"
    )
    .statement()
    .await?;
    db::query!("INSERT OR IGNORE INTO orders (id, user_id, total) VALUES (1, 1, 2500), (2, 1, 4200), (3, 2, 900)")
        .statement()
        .await?;

    Ok(())
}

/// Lists the users, with one query.
pub(crate) async fn index() -> laravel::Result<String> {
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
pub(crate) async fn show(Params(id): Params<i64>) -> laravel::Result<String> {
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
pub(crate) async fn orders(Params(id): Params<i64>) -> laravel::Result<String> {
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

/// Queries a table that does not exist, so the query fails and the request fails
/// with it.
pub(crate) async fn query_error() -> laravel::Result<String> {
    db::query!("SELECT * FROM invoices WHERE paid = 0")
        .select()
        .await?;

    Ok("The query worked".to_owned())
}
