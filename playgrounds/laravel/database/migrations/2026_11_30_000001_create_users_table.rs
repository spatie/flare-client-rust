use laravel::db::AnyTransaction;

/// Creates the `users` table.
pub(crate) async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.query("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT NOT NULL)")
        .statement()
        .await?;

    Ok(())
}
