use laravel::db::AnyTransaction;

/// Creates the `order_items` table: the products of each order, with the price
/// in cents at the time of the order.
pub(crate) async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.query("CREATE TABLE order_items (id INTEGER PRIMARY KEY, order_id INTEGER NOT NULL, product_id INTEGER NOT NULL, quantity INTEGER NOT NULL, price INTEGER NOT NULL)")
        .statement()
        .await?;
    tx.query("CREATE INDEX order_items_order_id ON order_items (order_id)")
        .statement()
        .await?;

    Ok(())
}
