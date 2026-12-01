use laravel::db::AnyTransaction;

/// Creates the `products` table, with the price of each product in cents.
pub(crate) async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.query("CREATE TABLE products (id INTEGER PRIMARY KEY, name TEXT NOT NULL, price INTEGER NOT NULL, stock INTEGER NOT NULL)")
        .statement()
        .await?;

    Ok(())
}
