use laravel::db::AnyTransaction;

/// Creates the `orders` table, with the total of each order in cents.
pub(crate) async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.query("CREATE TABLE orders (id INTEGER PRIMARY KEY, user_id INTEGER NOT NULL, total INTEGER NOT NULL)")
        .statement()
        .await?;

    Ok(())
}
