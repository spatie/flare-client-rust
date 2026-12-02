//! The user handlers, under `/api/users`. Each query becomes a query span in the trace of the
//! request.

use crate::models::User;

/// Lists the names of the users, with one query.
pub async fn index() -> laravel::Result<String> {
    let names = User::query().order_by(User::id).pluck(User::name).await?;

    Ok(names.join(", "))
}

/// Shows one user. Route model binding reads the user with a query that binds the id from the
/// route.
pub async fn show(user: User) -> String {
    format!("{} <{}>", user.name, user.email)
}
