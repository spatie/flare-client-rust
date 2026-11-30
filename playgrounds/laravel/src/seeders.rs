//! The seed data of the app. `migrate --seed` and `db:seed` run the default
//! seeder, which Laravel finds in the `app` crate.

use laravel::db;

/// Adds two users and three orders.
#[laravel::db::seeder(default)]
pub async fn database() -> laravel::Result<()> {
    db::query!(
        "INSERT INTO users (id, name, email) VALUES (1, 'Ada Lovelace', 'ada@example.com'), (2, 'Grace Hopper', 'grace@example.com')"
    )
    .statement()
    .await?;
    db::query!(
        "INSERT INTO orders (id, user_id, total) VALUES (1, 1, 2500), (2, 1, 4200), (3, 2, 900)"
    )
    .statement()
    .await?;

    Ok(())
}
