//! The handlers that log a user in and out, under `/login/{user}` and `/logout`. After a login,
//! the reports of the web routes show that user in Flare.
//!
//! Both routes take a `GET` request, so a link in the browser or `curl` can log in without a
//! form or a CSRF token.

use laravel::auth::Auth;

use crate::models::User;

/// Logs the user in. Later requests with the session cookie have that user.
pub async fn store(auth: Auth<User>, user: User) -> laravel::Result<String> {
    auth.login(&user).await?;

    Ok(format!("Logged in as {} <{}>", user.name, user.email))
}

/// Logs the user out.
pub async fn destroy(auth: Auth<User>) -> laravel::Result<&'static str> {
    auth.logout().await?;

    Ok("Logged out")
}
